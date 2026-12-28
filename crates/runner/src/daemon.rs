//! The runner daemon, `mintswarm-runner run`: it holds the runner directory, keeps a session
//! with the plane, polls the harness accounts' usage limits and serves the job tools service on
//! the directory's socket.
//!
//! [`start`] opens the runner directory with [`runner_dir::open`], which checks the plane
//! address and the job tools socket's path, takes the directory's lock and makes `run/` with mode
//! 0700, and reads the identity `join` wrote there ([`RunnerIdentity::read`]): a bare directory
//! has none, and one whose identity cannot be read, a missing or broken key included, stops the
//! start. It then runs the start-up probe, the built-in and machine definitions ([`probe`]), at
//! once on a thread of its own, waiting at most the longest probe timeout, and records its
//! results in the store. It then opens the memory store's clone ([`StoreClone`]) at
//! `memory/store.git` with the probe's `tool.git` result, and the
//! job records ([`JobRecords`]) in `run/jobs/`, and binds the job tools socket `run/tools.sock`
//! with [`ToolsServer::bind`]: a socket already there was left by a killed daemon, since the lock
//! is held, and is removed; any other entry there stops the start and is left in place. The
//! socket gets mode 0600, and only then does the daemon write the ready line
//! `mintswarm-runner: running in <dir>`. It starts the usage poll of each harness the config
//! enables ([`crate::harness::usage`]), beside the session and whatever its state, so that a
//! hanging CLI delays no heartbeat, and the probe [`probe::Timer`], which probes again every
//! [`probe::PROBE_INTERVAL`] and publishes the capabilities when the store reports a change. It
//! spawns the [`session::Session`], which in a bare directory registers once, then opens a
//! `Connect` stream with an observer `Hello` carrying the latest capabilities, the store's
//! outbox position and the code stores of the runner directory on every cycle, with a bearer from the access-token client in a joined one,
//! heartbeats with the latest limits the polls read and the capabilities' digest, sends a
//! `CapabilitiesUpdate` when they change, answers credential requests by their `request_id` and
//! reconnects with backoff. It then spawns the store task ([`repo_stores::StoreTask`]), which on
//! each change of the session's facts opens or creates the runner's stores under `repos/` with
//! the probe's `tool.git` result, fetches each location's ref with an unfenced fetch credential
//! from the session, and publishes the set ([`Daemon::repo_stores`]), and last serves
//! [`JobTools`] on the socket. The probes and the polls
//! run with the environment [`start_with`] is given, the process's for [`start`]. The service's saves open
//! their pull requests on the runner config's `github.api`, GitHub's API
//! ([`mintswarm_github::GITHUB_API`]) by default, for the repository the memory store's remote
//! names on its `github.git` ([`PullRequestHost::from_config`]). The clone fetches and pushes with
//! the credential helper answering for that git host, trusting its `github.ca_file` for it when one
//! is set ([`GitHostSettings::from_config`]).
//!
//! A bare directory serves a plane whose authentication is relaxed behind its development flag:
//! the session sends the relaxed `Register` with only its version, no `Authenticate`, and
//! `Connect` without a bearer. A joined directory always authenticates, so it cannot connect to
//! such a plane, which gives no access token.
//!
//! The daemon's [`Store`], whose lock owns the runner directory, is shared: the daemon, the
//! session, the service, the job records and every blocking task they start, a save's commit and bundle task
//! and its push task included, hold a clone, so the lock outlives every handler and every
//! blocking task except a memory store fetch, which runs in the clone's own blocking task; the
//! clone's fetch lock and git's own lock files guard that fetch.
//!
//! [`Daemon::shutdown`] aborts the store task and stops the server, the usage polls and the probe
//! timer side by side. It signals them to end, waits at most [`SHUTDOWN_GRACE`] for the serve
//! task, the poll tasks and the timer task together, aborts what is left after that, and removes
//! the socket. A CLI or
//! probe under way is asked to end and killed when it does not, which takes less than the grace.
//! Dropping the daemon aborts the store task, the server, the polls and the timer, which kills
//! such a CLI or probe at once, and removes the socket as well.
//!
//! The daemon writes no journal and no step records, and its log names no token.

pub mod job_records;
pub mod job_tools;
pub mod repo_stores;
pub mod session;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mintswarm_config::RunnerConfig;
use mintswarm_domain::facts::catalogue::Harness;
use tokio::sync::watch;

use crate::exec::git::{GitHostSettings, RepoStores, unknown_git_probe};
use crate::exec::store::Store;
use crate::harness::usage::{Polls, Setup};
use crate::memory::save::PullRequestHost;
use crate::memory::store::{StoreClone, StoreCloneError};
use crate::plane_auth::{IdentityError, RunnerIdentity};
use crate::probe::{self, Capabilities, PROBE_INTERVAL, Timer};
use crate::runner_dir::{self, RunnerDirError, TOOLS_SOCKET};
use job_records::{JobRecords, RecordError};
use job_tools::{JobTools, SocketError, ToolsServer};
use repo_stores::StoreTask;
use session::{
    Backoff, Credentials, DEFAULT_BACKOFF_BASE, DEFAULT_BACKOFF_CAP, Session, SessionConfig,
};

/// The longest [`Daemon::shutdown`] waits for the job tools server, the usage polls and the probe
/// timer, side by side, to stop gracefully.
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// Why the daemon did not start.
#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    /// The runner directory cannot be opened.
    #[error(transparent)]
    RunnerDir(#[from] RunnerDirError),
    /// The directory is joined to a plane, but its identity cannot be read. The message is the
    /// [`IdentityError`]'s, which holds none of the key's text.
    #[error(transparent)]
    Identity(IdentityError),
    /// The memory store's clone cannot be opened.
    #[error("cannot open the memory store's clone")]
    MemoryStore(#[source] StoreCloneError),
    /// The job records' directory cannot be opened.
    #[error("cannot open the job records")]
    Records(#[source] RecordError),
    /// The job tools socket cannot be bound.
    #[error("cannot serve the job tools socket")]
    Socket(#[source] SocketError),
}

/// A log shared by the daemon's parts: every clone writes to the same destination, one write at
/// a time.
#[derive(Clone)]
pub struct SharedLog(Arc<Mutex<Box<dyn Write + Send>>>);

impl SharedLog {
    /// A shared log over `log`.
    pub fn new(log: impl Write + Send + 'static) -> SharedLog {
        SharedLog(Arc::new(Mutex::new(Box::new(log))))
    }
}

impl Write for SharedLog {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .flush()
    }

    /// Formats the whole text and passes it on in one `write_all`, so that no warning, which
    /// the process's log writes to the same stderr, splits a line.
    fn write_fmt(&mut self, args: std::fmt::Arguments<'_>) -> std::io::Result<()> {
        let text = args.to_string();
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .write_all(text.as_bytes())
    }
}

/// A running daemon: the job tools server, the session, the usage polls, the probe timer, and
/// the store, with it the runner directory's lock.
#[derive(Debug)]
pub struct Daemon {
    config: RunnerConfig,
    // Dropped before the session, which it holds a clone of.
    stores: StoreTask,
    // Dropped first, so the socket goes before the session and the lock.
    tools: ToolsServer,
    session: Arc<Session>,
    polls: Polls,
    probes: Timer,
    // Dropped last, so the lock outlives the server and the session.
    _held: Arc<Mutex<Store>>,
}

impl Daemon {
    /// The runner config the daemon started with.
    pub fn config(&self) -> &RunnerConfig {
        &self.config
    }

    /// The session with the plane.
    pub fn session(&self) -> &Session {
        &self.session
    }

    /// A receiver of the runner's stores under `repos/`, as the store task last published them:
    /// `None` until the first set is built.
    pub fn repo_stores(&self) -> watch::Receiver<Option<Arc<RepoStores>>> {
        self.stores.stores()
    }

    /// The job tools socket's path.
    pub fn socket(&self) -> &Path {
        self.tools.path()
    }

    /// Aborts the store task, and stops the job tools server, the usage polls and the probe timer
    /// side by side: signals them to end, waits at most [`SHUTDOWN_GRACE`] for the serve task,
    /// the poll tasks and the timer task together and aborts what is left after that, which stops
    /// accepting and kills a CLI or probe still running, and removes the socket in both cases. Handlers still running
    /// on their connections' tasks end with the runtime.
    pub async fn shutdown(&mut self) {
        self.stores.abort();
        tokio::join!(
            self.tools.shutdown(SHUTDOWN_GRACE),
            self.polls.shutdown(SHUTDOWN_GRACE),
            self.probes.shutdown(SHUTDOWN_GRACE)
        );
    }
}

/// Opens the runner directory `dir`, probes the machine, starts the session with the plane, the
/// usage polls of the config's harnesses and the probe timer, with this process's environment,
/// and serves the job tools socket on the current tokio runtime, logging to `log`, with the
/// default reconnect backoff.
///
/// # Errors
///
/// As [`start_with`].
pub fn start(dir: &Path, log: impl Write + Send + 'static) -> Result<Daemon, DaemonError> {
    start_with(
        dir,
        Backoff::new(DEFAULT_BACKOFF_BASE, DEFAULT_BACKOFF_CAP),
        std::env::vars_os().collect(),
        log,
    )
}

/// [`start`] with the reconnect backoff `backoff`, which tests shorten, and the environment
/// `environment` the probes and the usage polls run with, whose `PATH` finds their CLIs.
///
/// # Errors
///
/// [`DaemonError::RunnerDir`] with the errors of [`runner_dir::open`],
/// [`DaemonError::Identity`] when the directory is joined but its identity cannot be read,
/// [`DaemonError::MemoryStore`] when the memory store's clone cannot be opened,
/// [`DaemonError::Records`] when `run/jobs` cannot be made a directory, and
/// [`DaemonError::Socket`] when the socket cannot be bound; all before the session starts.
pub fn start_with(
    dir: &Path,
    backoff: Backoff,
    environment: BTreeMap<OsString, OsString>,
    log: impl Write + Send + 'static,
) -> Result<Daemon, DaemonError> {
    let (config, mut store) = runner_dir::open(dir)?;
    let credentials = match RunnerIdentity::read(dir) {
        Ok(identity) => Some(Credentials::new(identity)),
        Err(IdentityError::NotRegistered(_)) => None,
        Err(error) => return Err(DaemonError::Identity(error)),
    };
    let mut log = SharedLog::new(log);
    let capabilities = start_up_probe(dir, config.harnesses(), &environment, &log);
    if let Err(err) = store.record_probes(&capabilities.results) {
        // The results still go to the plane; the timer records the next ones.
        let _ = writeln!(
            log,
            "mintswarm-runner: probes: cannot record the results: {err}"
        );
    }
    let git = capabilities
        .result("tool.git")
        .cloned()
        .unwrap_or_else(unknown_git_probe);
    let held = Arc::new(Mutex::new(store));
    let host = GitHostSettings::from_config(&config, dir);
    let clone =
        StoreClone::open(dir, &git, &host, log.clone()).map_err(DaemonError::MemoryStore)?;
    let records = JobRecords::open(dir, Arc::clone(&held)).map_err(DaemonError::Records)?;
    let socket = dir.join(TOOLS_SOCKET);
    let listener = ToolsServer::bind(&socket).map_err(DaemonError::Socket)?;
    // `open` refuses a config without a plane address.
    let mut session_config = SessionConfig::new(config.plane_address().unwrap_or_default());
    session_config.workers_total = u32::try_from(config.workers()).unwrap_or(u32::MAX);
    session_config.backoff = backoff;
    session_config.store = Some(Arc::clone(&held));
    session_config.credentials = credentials;
    session_config.runner_dir = Some(dir.to_path_buf());
    // A log that cannot be written leaves the daemon running.
    let _ = writeln!(log, "mintswarm-runner: running in {}", dir.display());
    let _ = log.flush();
    let (polls, limits) = Polls::spawn(
        config.harnesses(),
        config.usage_poll_interval(),
        environment.clone(),
        log.clone(),
    );
    session_config.limits = limits;
    let (publish, published) = watch::channel(capabilities);
    session_config.capabilities = published;
    let probes = Timer::spawn(
        dir.to_path_buf(),
        config.harnesses().to_vec(),
        PROBE_INTERVAL,
        environment,
        Arc::clone(&held),
        publish,
        log.clone(),
    );
    let session = Arc::new(Session::spawn(session_config, log.clone()));
    let stores = StoreTask::spawn(dir.to_path_buf(), git, host, Arc::clone(&session), log);
    let service = JobTools::new(
        Arc::clone(&session),
        Arc::new(clone),
        records,
        Arc::clone(&held),
        PullRequestHost::from_config(&config),
    );
    let tools = ToolsServer::serve(&socket, listener, service);
    Ok(Daemon {
        config,
        stores,
        tools,
        session,
        polls,
        probes,
        _held: held,
    })
}

/// Runs the built-in and machine probes of `dir` at once, on a thread with a runtime of its own
/// so that the caller's runtime need not be driven, and gives what they found. When the thread
/// cannot run them, it logs why and gives nothing, so that the daemon still starts.
fn start_up_probe(
    dir: &Path,
    enabled: &[Harness],
    environment: &BTreeMap<OsString, OsString>,
    log: &SharedLog,
) -> Capabilities {
    let ran = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|err| format!("its runtime cannot be built: {err}"))?;
                let mut log = log.clone();
                let merged = probe::local(dir, &mut log);
                let setup = Setup::new(environment.clone());
                Ok(runtime.block_on(probe::probe(&merged, enabled, &setup, &mut log)))
            })
            .join()
            .unwrap_or_else(|_| Err("its thread panicked".to_owned()))
    });
    ran.unwrap_or_else(|why: String| {
        let mut log = log.clone();
        // A log that cannot be written leaves the daemon starting.
        let _ = writeln!(
            log,
            "mintswarm-runner: probes: the start-up probe did not run, {why}; the daemon starts \
             with no capabilities until the next run"
        );
        let _ = log.flush();
        Capabilities::default()
    })
}
