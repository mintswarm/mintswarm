//! The runner daemon, `mintswarm-runner run`: it holds the runner directory, keeps a session
//! with the plane, polls the harness accounts' usage limits and serves the job tools service on
//! the directory's socket.
//!
//! [`start`] opens the runner directory with [`runner_dir::open`], which checks the plane
//! address and the job tools socket's path, takes the directory's lock and makes `run/` with mode
//! 0700. It then opens the memory store's clone ([`StoreClone`]) at `memory/store.git` and the
//! job records ([`JobRecords`]) in `run/jobs/`, and binds the job tools socket `run/tools.sock`
//! with [`ToolsServer::bind`]: a socket already there was left by a killed daemon, since the lock
//! is held, and is removed; any other entry there stops the start and is left in place. The
//! socket gets mode 0600, and only then does the daemon write the ready line
//! `mintswarm-runner: running in <dir>`. It starts the usage poll of each harness the config
//! enables ([`crate::harness::usage`]), beside the session and whatever its state, so that a
//! hanging CLI delays no heartbeat. It spawns the [`session::Session`], which registers once, then
//! authenticates and opens a `Connect` stream with an observer `Hello` on every cycle, heartbeats
//! with the latest limits the polls read, answers credential requests by their `request_id` and
//! reconnects with backoff, and last serves [`JobTools`] on the socket. The service's saves open
//! their pull requests on the runner config's `github.api`, GitHub's API
//! ([`mintswarm_github::GITHUB_API`]) by default, for the repository the memory store's remote
//! names on its `github.git` ([`PullRequestHost::from_config`]). The clone fetches and pushes with
//! the credential helper answering for that git host, trusting its `github.ca_file` for it when one
//! is set ([`GitHostSettings::from_config`]).
//!
//! While the plane's authentication is relaxed behind its development flag, the
//! handshake is sent with empty values: `Register` and `Authenticate` at their defaults, and
//! `Connect` without a bearer unless `Authenticate` returns an access token. The plane ignores
//! them, and the runner needs no change when authentication becomes real.
//!
//! The daemon's [`Store`], whose lock owns the runner directory, is shared: the daemon, the
//! service, the job records and every blocking task they start, a save's commit and bundle task
//! and its push task included, hold a clone, so the lock outlives every handler and every
//! blocking task except a memory store fetch, which runs in the clone's own blocking task; the
//! clone's fetch lock and git's own lock files guard that fetch.
//!
//! [`Daemon::shutdown`] stops the server and the usage polls side by side. It signals both to
//! end, waits at most [`SHUTDOWN_GRACE`] for the serve task and the poll tasks together, aborts
//! what is left after that, and removes the socket. A CLI under way is asked to end and killed
//! when it does not, which takes less than the grace. Dropping the daemon aborts the server and
//! the polls, which kills such a CLI at once, and removes the socket as well.
//!
//! The daemon writes no journal and no step records, and its log names no token.

pub mod job_records;
pub mod job_tools;
pub mod session;

use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mintswarm_config::RunnerConfig;

use crate::exec::git::{GitHostSettings, unknown_git_probe};
use crate::exec::store::Store;
use crate::harness::usage::Polls;
use crate::memory::save::PullRequestHost;
use crate::memory::store::{StoreClone, StoreCloneError};
use crate::runner_dir::{self, RunnerDirError, TOOLS_SOCKET};
use job_records::{JobRecords, RecordError};
use job_tools::{JobTools, SocketError, ToolsServer};
use session::{Backoff, DEFAULT_BACKOFF_BASE, DEFAULT_BACKOFF_CAP, Session, SessionConfig};

/// The longest [`Daemon::shutdown`] waits for the job tools server and the usage polls, side by
/// side, to stop gracefully.
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// Why the daemon did not start.
#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    /// The runner directory cannot be opened.
    #[error(transparent)]
    RunnerDir(#[from] RunnerDirError),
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
}

/// A running daemon: the job tools server, the session, the usage polls, and the store, with it
/// the runner directory's lock.
#[derive(Debug)]
pub struct Daemon {
    config: RunnerConfig,
    // Dropped first, so the socket goes before the session and the lock.
    tools: ToolsServer,
    session: Arc<Session>,
    polls: Polls,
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

    /// The job tools socket's path.
    pub fn socket(&self) -> &Path {
        self.tools.path()
    }

    /// Stops the job tools server and the usage polls side by side: signals both to end, waits
    /// at most [`SHUTDOWN_GRACE`] for the serve task and the poll tasks together and aborts what
    /// is left after that, which stops accepting and kills a CLI still running, and removes the
    /// socket in both cases. Handlers still running on their connections' tasks end with the
    /// runtime.
    pub async fn shutdown(&mut self) {
        tokio::join!(
            self.tools.shutdown(SHUTDOWN_GRACE),
            self.polls.shutdown(SHUTDOWN_GRACE)
        );
    }
}

/// Opens the runner directory `dir`, starts the session with the plane and the usage polls of the
/// config's harnesses, with the CLIs on this process's `PATH`, and serves the job tools socket on
/// the current tokio runtime, logging to `log`, with the default reconnect backoff.
///
/// # Errors
///
/// As [`start_with`].
pub fn start(dir: &Path, log: impl Write + Send + 'static) -> Result<Daemon, DaemonError> {
    start_with(
        dir,
        Backoff::new(DEFAULT_BACKOFF_BASE, DEFAULT_BACKOFF_CAP),
        log,
    )
}

/// [`start`] with the reconnect backoff `backoff`, which tests shorten.
///
/// # Errors
///
/// [`DaemonError::RunnerDir`] with the errors of [`runner_dir::open`],
/// [`DaemonError::MemoryStore`] when the memory store's clone cannot be opened,
/// [`DaemonError::Records`] when `run/jobs` cannot be made a directory, and
/// [`DaemonError::Socket`] when the socket cannot be bound; all before the session starts.
pub fn start_with(
    dir: &Path,
    backoff: Backoff,
    log: impl Write + Send + 'static,
) -> Result<Daemon, DaemonError> {
    let (config, store) = runner_dir::open(dir)?;
    let held = Arc::new(Mutex::new(store));
    let mut log = SharedLog::new(log);
    let clone = StoreClone::open(
        dir,
        &unknown_git_probe(),
        &GitHostSettings::from_config(&config, dir),
        log.clone(),
    )
    .map_err(DaemonError::MemoryStore)?;
    let records = JobRecords::open(dir, Arc::clone(&held)).map_err(DaemonError::Records)?;
    let socket = dir.join(TOOLS_SOCKET);
    let listener = ToolsServer::bind(&socket).map_err(DaemonError::Socket)?;
    // `open` refuses a config without a plane address.
    let mut session_config = SessionConfig::new(config.plane_address().unwrap_or_default());
    session_config.workers_total = u32::try_from(config.workers()).unwrap_or(u32::MAX);
    session_config.backoff = backoff;
    // A log that cannot be written leaves the daemon running.
    let _ = writeln!(log, "mintswarm-runner: running in {}", dir.display());
    let _ = log.flush();
    let (polls, limits) = Polls::spawn(
        config.harnesses(),
        config.usage_poll_interval(),
        std::env::vars_os().collect(),
        log.clone(),
    );
    session_config.limits = limits;
    let session = Arc::new(Session::spawn(session_config, log));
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
        tools,
        session,
        polls,
        _held: held,
    })
}
