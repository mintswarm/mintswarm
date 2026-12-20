//! Short-lived Postgres instances with durability off, for tests.
//!
//! Each test process starts at most one instance, the first time [`database`] or [`instance`]
//! is called, and every [`database`] call creates a database of its own on it. The instance
//! comes from local binaries (`initdb` and `postgres` from `MINTSWARM_PG_BIN`, `PATH` or
//! `pg_config --bindir`) or, failing those, from `docker` or `podman` running an image they
//! already hold (`MINTSWARM_PG_IMAGE`, default `postgres:17`). Nothing is ever downloaded.
//! `fsync`, `synchronous_commit` and `full_page_writes` are off.
//!
//! The binaries backend listens only on a Unix socket in a directory only its owner can open;
//! the container backend listens on a loopback port and requires a password generated for the
//! instance.
//!
//! [`migrated_database`] creates a database and applies a migration tree to it through
//! [`migrations::apply`](crate::migrations::apply), the path production uses.
//!
//! Every wait a test can meet here has a limit: each program the harness runs, each connection
//! and each statement. At the limit the error names the step that was waited for.
//!
//! When the test process ends, normally or killed, a watchdog child stops the server and
//! deletes its directory, or removes the container.
//!
//! ```no_run
//! # async fn example() -> Result<(), mintswarm_core::testing::pg::PgHarnessError> {
//! let db = mintswarm_core::testing::pg::database().await?;
//! let (client, connection) = db
//!     .config()
//!     .connect(tokio_postgres::NoTls)
//!     .await
//!     .expect("the test database accepts connections");
//! tokio::spawn(connection);
//! client.execute("CREATE TABLE t (id int)", &[]).await.expect("the table is created");
//! # Ok(())
//! # }
//! ```

mod binaries;
mod command;
mod container;
mod discovery;
mod error;
mod watchdog;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::OnceCell;
use tokio_postgres::{Client, Config, NoTls};

use crate::migrations::{self, Outcome};

pub use discovery::Backend;
pub use error::PgHarnessError;

use container::Container;
use discovery::Environment;
use watchdog::Watchdog;

/// How long one step may take: a program the harness runs, a connection, the creation of a
/// database or its migration. A whole test took at most 29.5 s under heavy load, so a step that
/// takes twice that is not merely slow.
const STEP_LIMIT: Duration = Duration::from_secs(60);
/// How long one attempt to reach a started instance may take before the next is made.
const ATTEMPT_LIMIT: Duration = Duration::from_secs(10);
/// How long the harness waits for a started instance to accept connections.
const READY_TIMEOUT: Duration = Duration::from_secs(60);
/// How long it waits between connection attempts.
const READY_INTERVAL: Duration = Duration::from_millis(100);

static INSTANCE: OnceCell<Instance> = OnceCell::const_new();
static NEXT_DATABASE: AtomicU64 = AtomicU64::new(0);

/// A database created for one caller on the process's instance.
#[derive(Debug, Clone)]
pub struct TestDatabase {
    name: String,
    config: Config,
}

impl TestDatabase {
    /// The database's name, unique in the instance.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The connection settings for this database.
    pub fn config(&self) -> &Config {
        &self.config
    }
}

/// The process's Postgres instance.
#[derive(Debug)]
pub struct Instance {
    backend: Backend,
    config: Config,
    dir: Option<PathBuf>,
    server_pid: Option<u32>,
    container_id: Option<String>,
    // Kept for the life of the process: only its exit closes the watchdog's pipe.
    _watchdog: Watchdog,
}

impl Instance {
    /// Where the instance comes from.
    pub fn backend(&self) -> &Backend {
        &self.backend
    }

    /// The instance's temporary directory, for the binaries backend.
    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// The server's process id, for the binaries backend.
    pub fn server_pid(&self) -> Option<u32> {
        self.server_pid
    }

    /// The container's id, for the container backend.
    pub fn container_id(&self) -> Option<&str> {
        self.container_id.as_deref()
    }
}

/// What a backend hands back once its server is started, before it is ready.
#[derive(Debug)]
pub(crate) struct Started {
    pub(crate) config: Config,
    pub(crate) dir: Option<PathBuf>,
    pub(crate) server: Option<Child>,
    pub(crate) container: Option<Container>,
    pub(crate) watchdog: Watchdog,
}

/// Creates a new database on the process's instance, starting the instance on the first call.
///
/// Connections are made on the caller's runtime and none is kept by the harness.
pub async fn database() -> Result<TestDatabase, PgHarnessError> {
    let instance = instance().await?;
    let name = format!(
        "msw_test_{}_{}",
        std::process::id(),
        NEXT_DATABASE.fetch_add(1, Ordering::Relaxed)
    );
    let connection = connect(&instance.config);
    let client = within("a connection to the instance", STEP_LIMIT, connection).await??;
    create(&client, &name, STEP_LIMIT).await?;
    let mut config = instance.config.clone();
    config.dbname(&name);
    Ok(TestDatabase { name, config })
}

/// Creates the database `name`.
async fn create(client: &Client, name: &str, limit: Duration) -> Result<(), PgHarnessError> {
    let statement = format!("CREATE DATABASE \"{name}\"");
    within("CREATE DATABASE", limit, client.batch_execute(&statement))
        .await?
        .map_err(|source| PgHarnessError::Connect { source })
}

/// Creates a new database as [`database`] does and applies `tree`, given as `(path relative to
/// the tree root, bytes)` pairs, to it through [`migrations::apply`].
pub async fn migrated_database(
    tree: &[(&str, &[u8])],
) -> Result<(TestDatabase, Outcome), PgHarnessError> {
    let db = database().await?;
    let outcome = migrate(db.config(), tree, STEP_LIMIT).await?;
    Ok((db, outcome))
}

/// Applies `tree` to the database of `config`.
async fn migrate(
    config: &Config,
    tree: &[(&str, &[u8])],
    limit: Duration,
) -> Result<Outcome, PgHarnessError> {
    within("the migrations", limit, migrations::apply(config, tree))
        .await?
        .map_err(|source| PgHarnessError::Migrate { source })
}

/// The process's instance, started on the first call and ready for connections.
pub async fn instance() -> Result<&'static Instance, PgHarnessError> {
    INSTANCE.get_or_try_init(start).await
}

async fn start() -> Result<Instance, PgHarnessError> {
    let (backend, started) = tokio::task::spawn_blocking(|| {
        let backend = discovery::discover(&Environment::from_process())?;
        let started = match &backend {
            Backend::Binaries { bindir } => binaries::start(bindir, STEP_LIMIT)?,
            Backend::Container { runtime, image } => container::start(runtime, image, STEP_LIMIT)?,
        };
        Ok::<_, PgHarnessError>((backend, started))
    })
    .await
    .map_err(|_| unfinished("the start task did not complete"))??;
    let Started {
        config,
        dir,
        mut server,
        container,
        watchdog,
    } = started;
    wait_ready(
        &config,
        dir.as_deref(),
        server.as_mut(),
        container.as_ref(),
        ATTEMPT_LIMIT,
        READY_TIMEOUT,
    )
    .await?;
    Ok(Instance {
        backend,
        config,
        dir,
        server_pid: server.as_ref().map(Child::id),
        container_id: container.map(|container| container.id),
        _watchdog: watchdog,
    })
}

/// Connects and runs `SELECT 1` until it succeeds, the server or container exits, or `total` is
/// up. One attempt may take `attempt`; `total` is looked at between attempts.
async fn wait_ready(
    config: &Config,
    dir: Option<&Path>,
    mut server: Option<&mut Child>,
    container: Option<&Container>,
    attempt: Duration,
    total: Duration,
) -> Result<(), PgHarnessError> {
    let begun = Instant::now();
    loop {
        let ready = within("a connection and SELECT 1", attempt, async {
            let client = connect(config).await?;
            client
                .simple_query("SELECT 1")
                .await
                .map_err(|source| PgHarnessError::Connect { source })
        });
        let Err(last) = ready.await.flatten() else {
            return Ok(());
        };
        if let Some(server) = server.as_deref_mut()
            && let Some(status) = server.try_wait()?
        {
            let log = dir.map(|dir| dir.join("postgres.log")).unwrap_or_default();
            return Err(PgHarnessError::CommandFailed {
                program: "postgres".to_owned(),
                status,
                output: std::fs::read_to_string(log).unwrap_or_default(),
            });
        }
        if let Some(container) = container.cloned() {
            tokio::task::spawn_blocking(move || container.ensure_running(STEP_LIMIT))
                .await
                .map_err(|_| unfinished("the container check did not complete"))??;
        }
        if begun.elapsed() >= total {
            return Err(PgHarnessError::NotReady {
                waited: begun.elapsed(),
                source: Box::new(last),
            });
        }
        tokio::time::sleep(READY_INTERVAL).await;
    }
}

/// Waits for `wait` for at most `limit`; at the limit the error names `step`.
async fn within<T>(
    step: &str,
    limit: Duration,
    wait: impl Future<Output = T>,
) -> Result<T, PgHarnessError> {
    tokio::time::timeout(limit, wait)
        .await
        .map_err(|_| PgHarnessError::TimedOut {
            step: step.to_owned(),
            waited: limit,
        })
}

/// The error for a blocking task that did not run to its end.
fn unfinished(what: &'static str) -> PgHarnessError {
    PgHarnessError::Io {
        source: std::io::Error::other(what),
    }
}

/// Connects with `config`, driving the connection on the caller's runtime.
async fn connect(config: &Config) -> Result<Client, PgHarnessError> {
    let (client, connection) = config
        .connect(NoTls)
        .await
        .map_err(|source| PgHarnessError::Connect { source })?;
    tokio::spawn(async move {
        // The connection ends when the client is dropped; its error has no one to go to.
        let _ = connection.await;
    });
    Ok(client)
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    use super::*;

    /// `AuthenticationOk` and `ReadyForQuery`: all a client needs to count as connected.
    const GREETING: &[u8] = b"R\0\0\0\x08\0\0\0\0Z\0\0\0\x05I";
    const SHORT: Duration = Duration::from_millis(200);

    /// The settings for a server that accepts every connection, sends `greeting` and then never
    /// answers.
    async fn silent_server(greeting: &'static [u8]) -> Config {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut held = Vec::new();
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                socket.write_all(greeting).await.unwrap();
                held.push(socket);
            }
        });
        let mut config = Config::new();
        config.host("127.0.0.1").port(port).user("postgres");
        config
    }

    #[track_caller]
    fn assert_gave_up_on(err: &PgHarnessError, expected: &str) {
        assert!(
            matches!(err, PgHarnessError::TimedOut { step, .. } if step == expected),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn a_silent_server_is_never_ready() {
        for greeting in [b"", GREETING] {
            let config = silent_server(greeting).await;
            let err = wait_ready(&config, None, None, None, SHORT, SHORT * 2)
                .await
                .unwrap_err();
            let PgHarnessError::NotReady { source, .. } = err else {
                panic!("not a readiness error: {err:?}");
            };
            assert_gave_up_on(&source, "a connection and SELECT 1");
        }
    }

    #[tokio::test]
    async fn the_step_a_silent_server_holds_up_is_named() {
        let config = silent_server(GREETING).await;
        let client = connect(&config).await.unwrap();
        let err = create(&client, "never", SHORT).await.unwrap_err();
        assert_gave_up_on(&err, "CREATE DATABASE");
        let err = migrate(&config, migrations::embedded(), SHORT)
            .await
            .unwrap_err();
        assert_gave_up_on(&err, "the migrations");
    }
}
