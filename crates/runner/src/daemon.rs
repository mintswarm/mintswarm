//! The runner daemon, `mintswarm-runner run`: it holds the runner directory and keeps a session
//! with the plane.
//!
//! [`start`] opens the runner directory with [`runner_dir::open`], which checks the plane
//! address and the job tools socket's path, takes the directory's lock and makes `run/`. It
//! writes the ready line `mintswarm-runner: running in <dir>` and spawns the
//! [`session::Session`], which registers once, then authenticates and opens a `Connect` stream
//! with an observer `Hello` on every cycle, heartbeats, answers credential requests by their
//! `request_id` and reconnects with backoff.
//!
//! While the plane's authentication is relaxed behind its loopback development flag, the
//! handshake is sent with empty values: `Register` and `Authenticate` at their defaults, and
//! `Connect` without a bearer unless `Authenticate` returns an access token. The plane ignores
//! them, and the runner needs no change when authentication becomes real.
//!
//! The daemon writes no journal and no step records, and its log names no token.

pub mod session;

use std::io::Write;
use std::path::Path;

use mintswarm_config::RunnerConfig;

use crate::exec::store::Store;
use crate::runner_dir::{self, RunnerDirError};
use session::{Backoff, DEFAULT_BACKOFF_BASE, DEFAULT_BACKOFF_CAP, Session, SessionConfig};

/// A running daemon: the store, and with it the runner directory's lock, and the session.
#[derive(Debug)]
pub struct Daemon {
    config: RunnerConfig,
    session: Session,
    // Dropped last, so the lock outlives the session.
    _store: Store,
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
}

/// Opens the runner directory `dir` and starts the session with the plane on the current tokio
/// runtime, logging to `log`, with the default reconnect backoff.
///
/// # Errors
///
/// The errors of [`runner_dir::open`], before the session starts.
pub fn start(dir: &Path, log: impl Write + Send + 'static) -> Result<Daemon, RunnerDirError> {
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
/// The errors of [`runner_dir::open`], before the session starts.
pub fn start_with(
    dir: &Path,
    backoff: Backoff,
    mut log: impl Write + Send + 'static,
) -> Result<Daemon, RunnerDirError> {
    let (config, store) = runner_dir::open(dir)?;
    // `open` refuses a config without a plane address.
    let mut session_config = SessionConfig::new(config.plane_address().unwrap_or_default());
    session_config.workers_total = u32::try_from(config.workers()).unwrap_or(u32::MAX);
    session_config.backoff = backoff;
    // A log that cannot be written leaves the daemon running.
    let _ = writeln!(log, "mintswarm-runner: running in {}", dir.display());
    let _ = log.flush();
    let session = Session::spawn(session_config, log);
    Ok(Daemon {
        config,
        session,
        _store: store,
    })
}
