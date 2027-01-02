//! The control plane's start: the leader lock, the readiness it reports, the migrations and the
//! reconciliation of `projects:` from `mintswarm.yaml`.
//!
//! One instance leads at a time. It holds [`LEADER_LOCK_KEY`], a Postgres session advisory lock,
//! on a dedicated connection; a second instance against the same database is a standby that
//! polls for the lock and reports itself not ready until the leader's session ends. The lock is
//! taken by polling `pg_try_advisory_lock`, so a standby holds no waiting statement and can tell
//! a held lock from a database it cannot reach.
//!
//! [`start`] takes the lock, applies the embedded migrations, reconciles the projects and starts
//! the readiness probe, and gives the [`Leader`], whose [`lost`](Leader::lost) resolves when the
//! lock's session ends.
//!
//! [`open_watch_log`] opens the watch log on every instance, leader or standby, once the leader
//! has applied its migration, and [`open_job_queue`] opens the job queue the same way, for the
//! instance's plane executor. [`open_pool`] gives a pool of one connection for a command's
//! short transactions.

use std::future::Future;
use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::DatabaseSettings;
use mintswarm_domain::hosting::MergeReads;
use mintswarm_domain::project::ProjectRecord;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_postgres::NoTls;

/// A database's connection config, as [`database_config`] gives it.
pub use tokio_postgres::Config;

use crate::limited::{AnswerLimit, LimitedClient};
use crate::migrations::{
    self, ApplyError, CodeFloors, DownError, DownEvent, DownOutcome, Outcome, plan_on, validate,
};
use crate::projects::{self, ReconcileError};
use crate::queue::{LockBounds, PgJobQueue, PgJobQueueError};
use crate::watch::{PgWatchLog, PgWatchLogError, WatchLog};

/// The session advisory lock key the leader holds: the ASCII bytes `mswmlead`, apart from
/// [`MIGRATION_LOCK_KEY`](crate::migrations::MIGRATION_LOCK_KEY).
pub const LEADER_LOCK_KEY: i64 = 0x6d73_776d_6c65_6164;

/// How long the leader lock's connection may be idle before TCP keepalives probe it.
const KEEPALIVE_IDLE: Duration = Duration::from_secs(10);

/// How many lock intervals one session check may take before the leader gives up its lead: a
/// slow answer is waited for, and only a check that has not answered by then counts as a loss.
const CHECK_INTERVALS: u32 = 3;

/// The bound on each readiness check.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// The most connections the plane's pool holds.
const POOL_SIZE: usize = 4;

/// The most connections the watch log's pool holds: ingest, pruning, the head poll and bursts
/// of watch reads share it, and an idle `Subscribe` stream holds none.
const WATCH_POOL_SIZE: usize = 16;

/// How long a watch log call waits for a pooled connection.
const WATCH_POOL_WAIT: Duration = Duration::from_secs(10);

/// The most connections the job queue's pool holds: the executor's takes, renewals, expiry
/// passes and its running jobs' ends share it.
const QUEUE_POOL_SIZE: usize = 8;

/// How long a job queue call waits for a pooled connection.
const QUEUE_POOL_WAIT: Duration = Duration::from_secs(10);

/// The most connections the pool of [`open_pool`] holds: a command's transactions run one at a
/// time.
const TX_POOL_SIZE: usize = 1;

/// How often the plane polls and checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Intervals {
    /// How often a standby tries for the lock, and the leader checks its session: 1 second by
    /// default.
    pub lock: Duration,
    /// How often the readiness probe runs: 2 seconds by default.
    pub probe: Duration,
}

impl Default for Intervals {
    fn default() -> Self {
        Self {
            lock: Duration::from_secs(1),
            probe: Duration::from_secs(2),
        }
    }
}

/// Why `database` settings do not give a connection config. It names neither the URL nor the
/// password, and keeps no source, whose text might quote them.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("database.url is not a Postgres connection string; its value is not shown")]
pub struct DatabaseConfigError;

/// The connection config of `database`: its URL, with the password replaced by
/// `database.password` when that is given. This is the one conversion from the settings.
pub fn database_config(settings: &DatabaseSettings) -> Result<Config, DatabaseConfigError> {
    let mut config: Config = settings
        .url
        .expose()
        .parse()
        .map_err(|_| DatabaseConfigError)?;
    if let Some(password) = &settings.password {
        config.password(password.expose());
    }
    Ok(config)
}

/// What `/readyz` reports. The plane is ready when all three hold.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Readiness {
    /// This instance holds the leader lock.
    pub leader: bool,
    /// The database answers.
    pub database: bool,
    /// Every embedded migration is applied.
    pub migrations: bool,
}

impl Readiness {
    /// Whether every check holds.
    pub fn is_ready(&self) -> bool {
        self.leader && self.database && self.migrations
    }

    /// The names of the checks that fail, in the order `leader`, `database`, `migrations`.
    pub fn failing(&self) -> Vec<&'static str> {
        [
            ("leader", self.leader),
            ("database", self.database),
            ("migrations", self.migrations),
        ]
        .into_iter()
        .filter(|(_, holds)| !holds)
        .map(|(name, _)| name)
        .collect()
    }
}

/// The held leader lock. Dropping it ends the lock's session, which releases the lock, and
/// stops the tasks [`start`] began.
#[derive(Debug)]
pub struct Leader {
    backend_pid: i32,
    lost: watch::Receiver<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for Leader {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl Leader {
    /// Polls for the leader lock every `interval` until this instance holds it, publishing to
    /// `readiness` whether the database answers and, while it waits, that it is not the leader.
    ///
    /// The lock is held on a dedicated connection with TCP keepalives on, apart from any pool.
    /// Its connect, the startup exchange included, waits at most `interval` or 2 seconds,
    /// whichever is longer, and the try and the read of the session's process id one `interval`
    /// each. A connection that fails, or gets no answer in time, is closed and made again at the
    /// next interval, so this never fails; it ends only once the lock is held. Once held, the
    /// session is checked with `SELECT 1` every `interval`. The lock counts as lost when its
    /// connection ends, a check fails, or a check has not answered within three intervals; a
    /// slower answer that comes in time keeps the lead.
    pub async fn acquire(
        config: &Config,
        interval: Duration,
        readiness: &watch::Sender<Readiness>,
    ) -> Leader {
        let mut config = config.clone();
        config
            .keepalives(true)
            .keepalives_idle(KEEPALIVE_IDLE)
            .connect_timeout(interval.max(PROBE_TIMEOUT));
        let publish = |database: bool, leader: bool| {
            readiness.send_modify(|state| {
                state.database = database;
                state.leader = leader;
            });
        };
        loop {
            match try_lock(&config, interval).await {
                Attempt::Held(mut client, closed) => {
                    let named = client
                        .query_one("SELECT pg_backend_pid()", &[])
                        .await
                        .and_then(|row| Ok(row.try_get::<_, i32>(0)?));
                    let Ok(backend_pid) = named else {
                        // The session went before it could be named; dropping the client
                        // closes it, and the lock goes with it.
                        drop(client);
                        publish(false, false);
                        tokio::time::sleep(interval).await;
                        continue;
                    };
                    client.limit_to(AnswerLimit::new(interval * CHECK_INTERVALS));
                    publish(true, true);
                    let (lost_tx, lost) = watch::channel(false);
                    let heartbeat = tokio::spawn(heartbeat(
                        *client,
                        closed,
                        interval,
                        lost_tx,
                        readiness.clone(),
                    ));
                    return Leader {
                        backend_pid,
                        lost,
                        tasks: vec![heartbeat],
                    };
                }
                Attempt::Taken => publish(true, false),
                Attempt::Unreachable => publish(false, false),
            }
            tokio::time::sleep(interval).await;
        }
    }

    /// The process id of the backend whose session holds the lock.
    pub fn backend_pid(&self) -> i32 {
        self.backend_pid
    }

    /// Resolves once the lock's session has ended or stopped answering.
    pub async fn lost(&mut self) {
        // An error means the heartbeat task is gone, which only happens once it has reported.
        let _ = self.lost.wait_for(|lost| *lost).await;
    }
}

/// The result of one try for the leader lock.
enum Attempt {
    /// The lock is held on this client; `closed` resolves when its connection ends.
    Held(Box<LimitedClient>, tokio::sync::oneshot::Receiver<()>),
    /// The database answered, and another session holds the lock.
    Taken,
    /// No connection could be made, or it failed during the try.
    Unreachable,
}

/// Connects and tries the lock once: the connect, its startup exchange included, bounded by
/// `interval` or [`PROBE_TIMEOUT`], whichever is longer, and the try by `interval`. A try that
/// fails or gets no answer drops its client, which closes the connection and ends its task.
async fn try_lock(config: &Config, interval: Duration) -> Attempt {
    let Ok(mut client) = LimitedClient::connect(
        config,
        interval.max(PROBE_TIMEOUT),
        AnswerLimit::new(interval),
    )
    .await
    else {
        return Attempt::Unreachable;
    };
    let Some(closed) = client.take_closed() else {
        return Attempt::Unreachable;
    };
    match client
        .query_one("SELECT pg_try_advisory_lock($1)", &[&LEADER_LOCK_KEY])
        .await
    {
        Ok(row) => match row.try_get::<_, bool>(0) {
            Ok(true) => Attempt::Held(Box::new(client), closed),
            Ok(false) => Attempt::Taken,
            Err(_) => Attempt::Unreachable,
        },
        Err(_) => Attempt::Unreachable,
    }
}

/// Watches the lock's session until it is lost, then reports the loss on `lost` and in
/// `readiness`. It owns the client, so the session lasts as long as it runs; a check left without
/// an answer leaves the client lost, so its end closes the connection.
async fn heartbeat(
    client: LimitedClient,
    closed: tokio::sync::oneshot::Receiver<()>,
    interval: Duration,
    lost: watch::Sender<bool>,
    readiness: watch::Sender<Readiness>,
) {
    let client = &client;
    watch_session(closed, interval, || async move {
        client.batch_execute("SELECT 1").await.map_err(drop)
    })
    .await;
    readiness.send_modify(|state| state.leader = false);
    let _ = lost.send(true);
}

/// Runs `check` every `interval` and returns once the session is lost: when `closed` resolves,
/// when a check fails, or when a check has not answered within [`CHECK_INTERVALS`] intervals.
/// A check that is slow but answers in time keeps the lead.
async fn watch_session<F, C>(
    mut closed: tokio::sync::oneshot::Receiver<()>,
    interval: Duration,
    mut check: C,
) where
    C: FnMut() -> F,
    F: Future<Output = Result<(), ()>>,
{
    loop {
        tokio::select! {
            _ = &mut closed => return,
            () = tokio::time::sleep(interval) => {}
        }
        tokio::select! {
            _ = &mut closed => return,
            answered = tokio::time::timeout(interval * CHECK_INTERVALS, check()) => {
                if !matches!(answered, Ok(Ok(()))) {
                    return;
                }
            }
        }
    }
}

/// What one readiness probe found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Probe {
    /// A pooled connection answered `SELECT 1`.
    pub database: bool,
    /// Nothing of `tree` is pending on the database.
    pub migrations: bool,
}

/// Checks that the database answers and that every migration of `tree` is applied, the wait for
/// a connection and each answer bounded by 2 seconds. A tree that fails its check, or no longer
/// matches the ledger, counts as migrations not current. A connection that got no answer is not
/// returned to the pool.
pub async fn probe(pool: &Pool, tree: &[(&str, &[u8])]) -> Probe {
    let down = Probe {
        database: false,
        migrations: false,
    };
    let Ok(Ok(object)) = tokio::time::timeout(PROBE_TIMEOUT, pool.get()).await else {
        return down;
    };
    let client = LimitedClient::new(object, AnswerLimit::new(PROBE_TIMEOUT));
    if client.batch_execute("SELECT 1").await.is_err() {
        return down;
    }
    let Ok(report) = validate(tree) else {
        return Probe {
            database: true,
            migrations: false,
        };
    };
    let migrations = plan_on(&client, &report, tree)
        .await
        .is_ok_and(|plan| plan.pending.is_empty());
    Probe {
        database: true,
        migrations,
    }
}

/// Runs [`probe`] every `interval` and publishes its result to `readiness`.
fn spawn_probe(
    pool: Pool,
    tree: &'static [(&'static str, &'static [u8])],
    interval: Duration,
    readiness: watch::Sender<Readiness>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let found = probe(&pool, tree).await;
            readiness.send_modify(|state| {
                state.database = found.database;
                state.migrations = found.migrations;
            });
            tokio::time::sleep(interval).await;
        }
    })
}

/// Applies the embedded migrations to the database of `config`, resolving and recording each
/// pending file's code-floor header through `floors`, and gives what was applied. When `floors`
/// carry the descent gate, it checks the ledger's code floor rows under the migration lock
/// before any file runs, and a refusal applies nothing; it does not check again after applying.
pub async fn migrate<M: MergeReads>(
    config: &Config,
    floors: &CodeFloors<M>,
) -> Result<Outcome, ApplyError> {
    migrations::apply(config, migrations::embedded(), floors).await
}

/// Reverts the database of `config` to the version `to` with the embedded migrations' down
/// files, giving each event to `on_event` as it happens, and gives what was reverted.
pub async fn migrate_down(
    config: &Config,
    to: &str,
    on_event: impl FnMut(&DownEvent),
) -> Result<DownOutcome, DownError> {
    migrations::down(config, migrations::embedded(), to, on_event).await
}

/// Opens the watch log on the database of `config`, on a pool of its own, from any instance.
///
/// The returned future tries [`PgWatchLog::new`] every `interval` until the store's tables exist,
/// and calls `report` with the error whenever its class changes, not on every try. A try that
/// got no answer is one more failure. It never fails, so its caller races it against its stop.
/// Fails only when the pool cannot be built.
pub fn open_watch_log(
    config: &Config,
    interval: Duration,
    report: impl FnMut(&PgWatchLogError) + Send + 'static,
) -> Result<impl Future<Output = PgWatchLog> + Send + 'static, StartError> {
    let pool = Pool::builder(Manager::new(config.clone(), NoTls))
        .max_size(WATCH_POOL_SIZE)
        .wait_timeout(Some(WATCH_POOL_WAIT))
        .create_timeout(Some(WATCH_POOL_WAIT))
        .runtime(Runtime::Tokio1)
        .build()
        .map_err(|_| StartError::Pool)?;
    Ok(wait_for_watch_log(
        pool,
        PgWatchLog::default_bounds(),
        interval,
        report,
    ))
}

/// Gives the watch log on `pool` under `bounds` once its epoch read succeeds, trying every
/// `interval` and calling `report` with the error whenever its class changes, as
/// [`open_watch_log`] describes. A try that got no answer is one more failure, and the next try
/// takes a fresh connection.
pub(crate) async fn wait_for_watch_log(
    pool: Pool,
    bounds: LockBounds,
    interval: Duration,
    mut report: impl FnMut(&PgWatchLogError) + Send + 'static,
) -> PgWatchLog {
    let mut reported = None;
    loop {
        match PgWatchLog::open(pool.clone(), bounds.clone()).await {
            Ok(store) => return store,
            Err(error) => {
                let class = PgWatchLog::failure(&error);
                if reported != Some(class) {
                    reported = Some(class);
                    report(&error);
                }
            }
        }
        tokio::time::sleep(interval).await;
    }
}

/// Opens the job queue on the database of `config`, on a pool of its own, from any instance.
///
/// The returned future tries [`PgJobQueue::schema_ready`] every `interval` until the queue's
/// schema, plane-wide jobs included, exists, which means the leader has applied its migrations,
/// and calls `report` with the error whenever its kind changes, not on every try. It never
/// fails, so its caller races it against its stop. Fails only when the pool cannot be built.
pub fn open_job_queue(
    config: &Config,
    interval: Duration,
    report: impl FnMut(&PgJobQueueError) + Send + 'static,
) -> Result<impl Future<Output = PgJobQueue> + Send + 'static, StartError> {
    let pool = Pool::builder(Manager::new(config.clone(), NoTls))
        .max_size(QUEUE_POOL_SIZE)
        .wait_timeout(Some(QUEUE_POOL_WAIT))
        .create_timeout(Some(QUEUE_POOL_WAIT))
        .runtime(Runtime::Tokio1)
        .build()
        .map_err(|_| StartError::Pool)?;
    Ok(wait_for_schema(PgJobQueue::new(pool), interval, report))
}

/// A pool of one connection to the database of `config`, for a command's short
/// [`PgTx`](crate::ext::PgTx) transactions, such as `mintswarm-server secret set`'s write. It
/// does not connect: the first [`PgTx::begin`](crate::ext::PgTx::begin) does, waiting at most 10
/// seconds for the connection. Fails only when the pool cannot be built.
pub fn open_pool(config: &Config) -> Result<Pool, StartError> {
    Pool::builder(Manager::new(config.clone(), NoTls))
        .max_size(TX_POOL_SIZE)
        .wait_timeout(Some(QUEUE_POOL_WAIT))
        .create_timeout(Some(QUEUE_POOL_WAIT))
        .runtime(Runtime::Tokio1)
        .build()
        .map_err(|_| StartError::Pool)
}

/// Gives `queue` once [`PgJobQueue::schema_ready`] succeeds, trying every `interval` and calling
/// `report` with the error whenever its kind changes, as [`open_job_queue`] describes. A try
/// that got no answer is one more failure, and the next try takes a fresh connection.
pub(crate) async fn wait_for_schema(
    queue: PgJobQueue,
    interval: Duration,
    mut report: impl FnMut(&PgJobQueueError) + Send + 'static,
) -> PgJobQueue {
    let mut reported = None;
    loop {
        match queue.schema_ready().await {
            Ok(()) => return queue,
            Err(error) => {
                let kind = std::mem::discriminant(&error);
                if reported != Some(kind) {
                    reported = Some(kind);
                    report(&error);
                }
            }
        }
        tokio::time::sleep(interval).await;
    }
}

/// Why [`start`] stopped after the lock was held.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// The migrations could not be applied.
    #[error(transparent)]
    Migrate(ApplyError),
    /// The pool could not be built.
    #[error("the database connection pool could not be built")]
    Pool,
    /// The projects could not be reconciled.
    #[error(transparent)]
    Reconcile(ReconcileError),
    /// The leader lock was lost while the plane started: while the migrations or the
    /// reconciliation ran, which were stopped and their connections closed.
    #[error("the leader lock was lost while the plane started")]
    LeaderLost,
}

/// Starts the plane on the database of `config`: waits for the leader lock as
/// [`Leader::acquire`] does, applies the embedded migrations with the code floors `floors`
/// resolves, as [`migrate`] does, runs the descent gate of `floors` again with
/// [`descend`](migrations::descend) over every code floor row, the ones it has just applied
/// included, answering from the floors' memo what an earlier check of the start asked, and a
/// refusal of either check is [`StartError::Migrate`] with [`ApplyError::Descent`]; it then
/// reconciles `projects` with
/// [`projects::reconcile`] on a pool of its own, and starts the readiness probe, which runs until
/// the returned [`Leader`] is dropped.
///
/// The migrations and the reconciliation race the loss of the leader lock: when it is lost
/// first, they are dropped, which closes their connections, and the start ends with
/// [`StartError::LeaderLost`]. That is what ends a migration file's statement, which has no
/// answer limit, on a server that has gone silent.
pub async fn start<M: MergeReads>(
    config: &Config,
    projects: &[ProjectRecord],
    readiness: &watch::Sender<Readiness>,
    intervals: Intervals,
    floors: &CodeFloors<M>,
) -> Result<Leader, StartError> {
    start_tree(
        config,
        projects,
        readiness,
        intervals,
        floors,
        migrations::embedded(),
    )
    .await
}

/// [`start`] with the migration tree `tree` in place of the embedded one, for the probe too.
pub(crate) async fn start_tree<M: MergeReads>(
    config: &Config,
    projects: &[ProjectRecord],
    readiness: &watch::Sender<Readiness>,
    intervals: Intervals,
    floors: &CodeFloors<M>,
    tree: &'static [(&'static str, &'static [u8])],
) -> Result<Leader, StartError> {
    let mut leader = Leader::acquire(config, intervals.lock, readiness).await;
    let work = async {
        migrations::apply(config, tree, floors)
            .await
            .map_err(StartError::Migrate)?;
        migrations::descend(config, floors)
            .await
            .map_err(StartError::Migrate)?;
        let pool = Pool::builder(Manager::new(config.clone(), NoTls))
            .max_size(POOL_SIZE)
            .wait_timeout(Some(PROBE_TIMEOUT))
            .create_timeout(Some(PROBE_TIMEOUT))
            .runtime(Runtime::Tokio1)
            .build()
            .map_err(|_| StartError::Pool)?;
        projects::reconcile(&pool, projects)
            .await
            .map_err(StartError::Reconcile)?;
        Ok(pool)
    };
    let pool = tokio::select! {
        biased;
        () = leader.lost() => return Err(StartError::LeaderLost),
        done = work => done?,
    };
    leader
        .tasks
        .push(spawn_probe(pool, tree, intervals.probe, readiness.clone()));
    Ok(leader)
}

#[cfg(all(test, feature = "pg-tests"))]
mod descent_test;
#[cfg(all(test, feature = "pg-tests"))]
mod start_test;
#[cfg(all(test, feature = "pg-tests"))]
mod unanswered_test;

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use tokio::sync::oneshot;

    use super::{CHECK_INTERVALS, watch_session};

    const INTERVAL: Duration = Duration::from_secs(1);

    /// One call of a fake session check.
    type Answer = std::pin::Pin<Box<dyn Future<Output = Result<(), ()>> + Send>>;

    /// A check whose `n`th call, counting from 0, takes `delay(n)` and then gives `answer(n)`.
    fn check(
        delay: impl Fn(u32) -> Duration,
        answer: impl Fn(u32) -> Result<(), ()>,
    ) -> (Arc<AtomicU32>, impl FnMut() -> Answer) {
        let calls = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&calls);
        let check = move || {
            let n = counter.fetch_add(1, Ordering::SeqCst);
            let (delay, answer) = (delay(n), answer(n));
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                answer
            }) as Answer
        };
        (calls, check)
    }

    #[tokio::test(start_paused = true)]
    async fn a_single_slow_check_keeps_the_lead() {
        let (_closed_tx, closed) = oneshot::channel::<()>();
        // The first check takes two intervals, longer than the interval but within the bound.
        let (calls, check) = check(
            |n| if n == 0 { INTERVAL * 2 } else { Duration::ZERO },
            |_| Ok(()),
        );
        let watched =
            tokio::time::timeout(INTERVAL * 20, watch_session(closed, INTERVAL, check)).await;
        assert!(watched.is_err(), "the session is still held");
        assert!(calls.load(Ordering::SeqCst) > 5, "later checks ran");
    }

    #[tokio::test(start_paused = true)]
    async fn a_check_that_never_answers_loses_the_lead_after_the_bound() {
        let (_closed_tx, closed) = oneshot::channel::<()>();
        let (_, check) = check(|_| Duration::from_secs(3600), |_| Ok(()));
        let started = tokio::time::Instant::now();
        watch_session(closed, INTERVAL, check).await;
        assert_eq!(started.elapsed(), INTERVAL + INTERVAL * CHECK_INTERVALS);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_check_loses_the_lead_at_once() {
        let (_closed_tx, closed) = oneshot::channel::<()>();
        let (_, check) = check(|_| Duration::ZERO, |n| if n < 2 { Ok(()) } else { Err(()) });
        let started = tokio::time::Instant::now();
        watch_session(closed, INTERVAL, check).await;
        assert_eq!(started.elapsed(), INTERVAL * 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_closed_connection_loses_the_lead_during_a_check() {
        let (closed_tx, closed) = oneshot::channel::<()>();
        let (_, check) = check(|_| Duration::from_secs(3600), |_| Ok(()));
        let watching = tokio::spawn(watch_session(closed, INTERVAL, check));
        tokio::time::sleep(INTERVAL + INTERVAL / 2).await;
        closed_tx.send(()).expect("the watcher listens");
        tokio::time::timeout(INTERVAL / 4, watching)
            .await
            .expect("the watcher returns at once")
            .expect("the watcher completes");
    }
}
