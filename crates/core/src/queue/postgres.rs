//! [`PgJobQueue`], the [`JobQueue`] in Postgres. Its SQL texts are all in `sql.rs`.
//!
//! A transaction owns its pooled connection and sends `BEGIN`, `COMMIT` and `ROLLBACK` itself.
//! An error that leaves the session healthy rolls back and returns the connection to the pool; a
//! transport error, a failed `ROLLBACK` or a future dropped while the transaction is open takes
//! the connection out of the pool and closes it, so the server rolls back and releases the lock.

use std::cmp::Reverse;
use std::collections::HashSet;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Object, Pool, PoolError};
use mintswarm_domain::ids::JobId;
use mintswarm_domain::job::{AttemptOutcome, BlockReason, Executor};
use mintswarm_domain::plane::Fence;
use mintswarm_domain::queue::{
    AttemptRecord, Edge, EdgeEnd, Expired, Expiry, Fenced, Holder, JobQueue, Kind, LoggedOutcome,
    NewEdge, NewJob, NewJobScope, Retries, RetryDecision, RetrySettings, Successors, TakeFilter,
    Taken,
};
use serde_json::Value;
use tokio_postgres::Row;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::ToSql;

use super::rows::{self, get, job_id, job_key, json_text, to_bigint};
use super::{DELAY_MAX, JOB_QUEUE_LOCK_KEY, LOCK_IDLE_DEFAULT, LOCK_WAIT_DEFAULT, sql};

/// Why a [`PgJobQueue`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum PgJobQueueError {
    /// No connection could be taken from the pool.
    #[error("no connection to the job queue's database")]
    Pool(#[source] PoolError),
    /// The database refused a statement, or the connection failed.
    #[error("the job queue's database failed")]
    Postgres(#[source] tokio_postgres::Error),
    /// The lock wait ran out (SQLSTATE `55P03`); the call can be retried.
    #[error("the job queue's lock was not granted in time")]
    Lock(#[source] tokio_postgres::Error),
    /// The edge would close a cycle; nothing changed.
    #[error("job {} blocked by job {} would close a cycle", blocked.0, blocker.0)]
    Cycle {
        /// The job that would wait.
        blocked: JobId,
        /// The job it would wait on.
        blocker: JobId,
    },
    /// The id names no job in the queue.
    #[error("no job {} in the queue", .0.0)]
    UnknownJob(JobId),
    /// An edge's new end indexes past the call's new jobs.
    #[error("an edge names new job {0}, past the call's new jobs")]
    EdgeIndex(usize),
    /// A job of this kind must belong to a work item.
    #[error("a {0} job must belong to a work item")]
    KindScope(Kind),
    /// The take filter names an executor that takes no lease, or a runner job with no runner.
    #[error("a take cannot select {0}")]
    Filter(String),
    /// Another job already holds the coalesce key.
    #[error("another job holds the coalesce key {0:?}")]
    DuplicateCoalesceKey(String),
    /// A runner id that would read back as a plane instance.
    #[error("the runner id {0:?} would read back as a plane instance")]
    Holder(mintswarm_domain::ids::RunnerId),
    /// A value is out of the store's or the domain's range.
    #[error("a job queue value is out of range: {0}")]
    OutOfRange(String),
}

impl PgJobQueueError {
    /// Whether the call may succeed when retried as it is: true for [`Self::Lock`] only.
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Lock(_))
    }

    /// Whether the session is still healthy after this error, so a rollback can return the
    /// connection to the pool.
    fn keeps_session(&self) -> bool {
        match self {
            Self::Postgres(error) | Self::Lock(error) => error.code().is_some(),
            Self::Pool(_) => false,
            _ => true,
        }
    }

    /// The SQLSTATE and constraint of a refused statement.
    fn refusal(&self) -> Option<(&SqlState, Option<&str>)> {
        match self {
            Self::Postgres(error) => error.as_db_error().map(|db| (db.code(), db.constraint())),
            _ => None,
        }
    }
}

/// A Postgres error as a [`PgJobQueueError`]: [`PgJobQueueError::Lock`] for a lock wait that
/// ran out.
pub(super) fn pg(error: tokio_postgres::Error) -> PgJobQueueError {
    if error.code() == Some(&SqlState::LOCK_NOT_AVAILABLE) {
        PgJobQueueError::Lock(error)
    } else {
        PgJobQueueError::Postgres(error)
    }
}

/// `duration` in whole milliseconds, rounded up, at least 1 (Postgres reads 0 as no limit) and
/// at most `i32::MAX`, the settings' range, as the settings' text.
fn millis(duration: Duration) -> String {
    let ms = duration.as_nanos().div_ceil(1_000_000);
    i32::try_from(ms).unwrap_or(i32::MAX).max(1).to_string()
}

/// `duration` in seconds for `make_interval`, at most [`DELAY_MAX`].
fn seconds(duration: Duration) -> f64 {
    duration.min(DELAY_MAX).as_secs_f64()
}

/// The per-kind overrides of `retries` as the two arrays a statement unnests, and the default.
fn overrides(retries: &RetrySettings) -> (Vec<String>, Vec<i64>, i64) {
    let (kinds, maxima) = retries
        .by_kind
        .iter()
        .map(|(kind, retries)| (kind.as_str().to_owned(), i64::from(retries.max_attempts)))
        .unzip();
    (kinds, maxima, i64::from(retries.default.max_attempts))
}

/// A [`JobQueue`] in Postgres, taking a connection from its pool for each call. Any number of
/// plane instances can share one queue: its writes are serialised by [`JOB_QUEUE_LOCK_KEY`].
#[derive(Clone)]
pub struct PgJobQueue {
    pool: Pool,
    lock_wait: String,
    idle: String,
}

impl std::fmt::Debug for PgJobQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgJobQueue")
            .field("pool", &self.pool.status())
            .field("lock_wait_ms", &self.lock_wait)
            .field("idle_ms", &self.idle)
            .finish()
    }
}

/// A leased job as a fenced primitive reads it.
struct FencedJob {
    key: i64,
    kind: Kind,
    rerun: bool,
    attempts: u32,
    holder: Holder,
    started_at: SystemTime,
    project: String,
    issue: Option<i64>,
}

impl PgJobQueue {
    /// A queue on `pool`, whose database holds the job queue's tables, with the default lock
    /// wait and idle limit.
    pub fn new(pool: Pool) -> Self {
        Self {
            pool,
            lock_wait: millis(LOCK_WAIT_DEFAULT),
            idle: millis(LOCK_IDLE_DEFAULT),
        }
    }

    /// The queue with a lock wait of `lock_wait` and an idle limit of `idle`, each rounded up to
    /// whole milliseconds, at least 1 and at most `i32::MAX`.
    #[must_use]
    pub fn with_lock_bounds(self, lock_wait: Duration, idle: Duration) -> Self {
        Self {
            lock_wait: millis(lock_wait),
            idle: millis(idle),
            ..self
        }
    }

    /// The plane's clock, Postgres `now()`: the time `HeartbeatAck.plane_time` reports.
    pub async fn plane_time(&self) -> Result<SystemTime, PgJobQueueError> {
        let object = self.pool.get().await.map_err(PgJobQueueError::Pool)?;
        let row = object.query_one(sql::PLANE_TIME, &[]).await.map_err(pg)?;
        get(&row, 0)
    }

    /// Runs `body` in one locking transaction: the prologue, the lock as the first statement
    /// that reads or writes, the clock reading the body stamps with, the body, the notification,
    /// and the commit, in that order.
    async fn locked<T>(
        &self,
        body: impl AsyncFnOnce(&Tx) -> Result<T, PgJobQueueError>,
    ) -> Result<T, PgJobQueueError> {
        let tx = Tx::new(&self.pool).await?;
        let result = async {
            tx.batch(sql::BEGIN).await?;
            tx.execute(sql::SETTINGS, &[&self.lock_wait, &self.idle])
                .await?;
            tx.execute(sql::LOCK, &[&JOB_QUEUE_LOCK_KEY]).await?;
            tx.execute(sql::CLOCK, &[]).await?;
            let value = body(&tx).await?;
            tx.batch(sql::NOTIFY).await?;
            Ok(value)
        }
        .await;
        tx.finish(result).await
    }
}

/// The work item, project and number columns of a new job.
async fn scope_columns(
    tx: &Tx,
    job: &NewJob,
) -> Result<(Option<i64>, Option<String>, Option<i64>), PgJobQueueError> {
    match &job.scope {
        NewJobScope::Item(item) => {
            let issue = to_bigint(item.issue.0, "issue")?;
            let parent = item
                .parent
                .as_ref()
                .map(|parent| to_bigint(parent.0, "parent issue"))
                .transpose()?;
            let row = tx
                .query_one(
                    sql::UPSERT_WORK_ITEM,
                    &[&item.project.0, &issue, &item.kind.as_str(), &parent],
                )
                .await?;
            Ok((Some(get(&row, 0)?), None, None))
        }
        NewJobScope::Service(service) => {
            if !job.kind.may_lack_work_item() {
                return Err(PgJobQueueError::KindScope(job.kind));
            }
            let issue = service
                .issue
                .as_ref()
                .map(|issue| to_bigint(issue.0, "issue"))
                .transpose()?;
            Ok((None, Some(service.project.0.clone()), issue))
        }
    }
}

/// Inserts `jobs` and `edges` in the open transaction and gives the new jobs' ids.
async fn insert_in(
    tx: &Tx,
    jobs: Vec<NewJob>,
    edges: Vec<NewEdge>,
) -> Result<Vec<JobId>, PgJobQueueError> {
    for edge in &edges {
        for end in [&edge.blocked, &edge.blocker] {
            if let EdgeEnd::New(index) = end
                && *index >= jobs.len()
            {
                return Err(PgJobQueueError::EdgeIndex(*index));
            }
        }
    }
    let mut keys = Vec::with_capacity(jobs.len());
    for job in &jobs {
        let (work_item, project, issue) = scope_columns(tx, job).await?;
        let requirements = json_text(&job.requirements);
        let payload = json_text(&job.payload);
        let row = tx
            .query_one(
                sql::INSERT_JOB,
                &[
                    &work_item,
                    &project,
                    &issue,
                    &job.kind.as_str(),
                    &job.executor.as_str(),
                    &requirements,
                    &payload,
                    &job.priority,
                    &seconds(job.delay),
                    &job.coalesce_key,
                ],
            )
            .await
            .map_err(|error| match (error.refusal(), &job.coalesce_key) {
                (Some((&SqlState::UNIQUE_VIOLATION, _)), Some(key)) => {
                    PgJobQueueError::DuplicateCoalesceKey(key.clone())
                }
                _ => error,
            })?;
        keys.push(get::<i64>(&row, 0)?);
    }
    let end = |end: &EdgeEnd| match end {
        EdgeEnd::Job(id) => job_key(id),
        EdgeEnd::New(index) => Ok(keys[*index]),
    };
    for edge in &edges {
        link_in(tx, end(&edge.blocked)?, end(&edge.blocker)?, edge.reason).await?;
    }
    Ok(keys.into_iter().map(job_id).collect())
}

/// Adds the edge "`blocked` blocked by `blocker`" in the open transaction, refusing a cycle.
async fn link_in(
    tx: &Tx,
    blocked: i64,
    blocker: i64,
    reason: BlockReason,
) -> Result<(), PgJobQueueError> {
    let row = tx
        .query_one(sql::CLOSES_CYCLE, &[&blocked, &blocker])
        .await?;
    if get::<bool>(&row, 0)? {
        return Err(PgJobQueueError::Cycle {
            blocked: job_id(blocked),
            blocker: job_id(blocker),
        });
    }
    tx.execute(sql::INSERT_EDGE, &[&blocked, &blocker, &reason.as_str()])
        .await
        .map_err(|error| match error.refusal() {
            Some((&SqlState::FOREIGN_KEY_VIOLATION, constraint)) => {
                let missing = if constraint.is_some_and(|name| name.contains("blocker")) {
                    blocker
                } else {
                    blocked
                };
                PgJobQueueError::UnknownJob(job_id(missing))
            }
            _ => error,
        })?;
    Ok(())
}

/// Deletes the jobs `keys` in the open transaction, with every work item left with no job, and
/// gives a new `open_since` to every job left with no blocker.
async fn delete_in(tx: &Tx, keys: &[i64]) -> Result<(), PgJobQueueError> {
    let keys = keys.to_vec();
    let dependants: Vec<i64> = tx
        .query(sql::DEPENDANTS, &[&keys])
        .await?
        .iter()
        .map(|row| get(row, 0))
        .collect::<Result<_, _>>()?;
    let items: Vec<i64> = tx
        .query(sql::DELETE_JOBS, &[&keys])
        .await?
        .iter()
        .map(|row| get::<Option<i64>>(row, 0))
        .filter_map(Result::transpose)
        .collect::<Result<_, _>>()?;
    tx.execute(sql::DELETE_EMPTY_WORK_ITEMS, &[&items]).await?;
    tx.execute(sql::REFRESH_OPEN_SINCE, &[&dependants]).await?;
    Ok(())
}

/// The leased job `fence` names, or `None` when the fence is not its current one.
async fn fenced_in(tx: &Tx, fence: &Fence) -> Result<Option<FencedJob>, PgJobQueueError> {
    let Ok(epoch) = i64::try_from(fence.lease_epoch.0) else {
        return Ok(None);
    };
    let Some(row) = tx
        .query_opt(sql::FENCED_JOB, &[&fence.attempt.0, &epoch])
        .await?
    else {
        return Ok(None);
    };
    let job = rows::job(&row)?;
    let lease = job
        .lease
        .ok_or_else(|| PgJobQueueError::OutOfRange("a leased job has no lease".to_owned()))?;
    let started_at = rows::granted_at(&row)?
        .ok_or_else(|| PgJobQueueError::OutOfRange("a lease has no grant time".to_owned()))?;
    Ok(Some(FencedJob {
        key: job_key(&job.id)?,
        kind: job.kind,
        rerun: job.rerun,
        attempts: job.attempts,
        holder: lease.holder,
        started_at,
        project: get(&row, 25)?,
        issue: get(&row, 26)?,
    }))
}

/// Logs the end of `job`'s attempt under `fence`, at the plane's clock.
async fn log_ended_in(
    tx: &Tx,
    job: &FencedJob,
    fence: &Fence,
    outcome: LoggedOutcome,
    usage: &Value,
) -> Result<(), PgJobQueueError> {
    let epoch = to_bigint(fence.lease_epoch.0, "lease_epoch")?;
    let usage = json_text(usage);
    tx.execute(
        sql::LOG_ENDED_ATTEMPT,
        &[
            &job.key,
            &job.project,
            &job.issue,
            &job.kind.as_str(),
            &fence.attempt.0,
            &epoch,
            &job.holder.to_string(),
            &job.started_at,
            &outcome.as_str(),
            &usage,
        ],
    )
    .await?;
    Ok(())
}

impl JobQueue for PgJobQueue {
    type Error = PgJobQueueError;

    async fn insert(
        &self,
        jobs: Vec<NewJob>,
        edges: Vec<NewEdge>,
    ) -> Result<Vec<JobId>, PgJobQueueError> {
        self.locked(async |tx| insert_in(tx, jobs, edges).await)
            .await
    }

    async fn link(&self, edge: Edge) -> Result<(), PgJobQueueError> {
        let blocked = job_key(&edge.blocked)?;
        let blocker = job_key(&edge.blocker)?;
        self.locked(async |tx| link_in(tx, blocked, blocker, edge.reason).await)
            .await
    }

    async fn unlink(&self, blocked: JobId, blocker: JobId) -> Result<(), PgJobQueueError> {
        let blocked = job_key(&blocked)?;
        let blocker = job_key(&blocker)?;
        self.locked(async |tx| {
            tx.execute(sql::DELETE_EDGE, &[&blocked, &blocker]).await?;
            tx.execute(sql::REFRESH_OPEN_SINCE, &[&vec![blocked]])
                .await?;
            Ok(())
        })
        .await
    }

    async fn take(
        &self,
        filter: TakeFilter,
        holder: Holder,
        lease: Duration,
    ) -> Result<Vec<Taken>, PgJobQueueError> {
        match (filter.executor, &filter.runner) {
            (Executor::Interactive | Executor::External, _) => {
                return Err(PgJobQueueError::Filter(format!(
                    "{} jobs, which take no lease",
                    filter.executor
                )));
            }
            (Executor::Runner, None) => {
                return Err(PgJobQueueError::Filter(
                    "runner jobs without a runner".to_owned(),
                ));
            }
            _ => {}
        }
        let holder = rows::holder_text(&holder)?;
        let runner = filter.runner.as_ref().map(|runner| runner.0.clone());
        let (kinds, maxima, default) = overrides(&filter.retries);
        let limit = i64::from(filter.limit);
        let lease = seconds(lease);
        let rows = self
            .locked(async |tx| {
                tx.query(
                    sql::TAKE,
                    &[
                        &filter.executor.as_str(),
                        &runner,
                        &default,
                        &kinds,
                        &maxima,
                        &limit,
                        &holder,
                        &lease,
                    ],
                )
                .await
            })
            .await?;
        let mut taken = rows
            .iter()
            .map(|row| {
                let key: i64 = get(row, 0)?;
                let job = rows::job(row)?;
                let attempt = job
                    .lease
                    .as_ref()
                    .map(|lease| lease.attempt.clone())
                    .ok_or_else(|| {
                        PgJobQueueError::OutOfRange("a granted job has no lease".to_owned())
                    })?;
                let fence = Fence {
                    attempt,
                    lease_epoch: job.lease_epoch.clone(),
                };
                Ok((key, Taken { job, fence }))
            })
            .collect::<Result<Vec<_>, PgJobQueueError>>()?;
        taken.sort_by_key(|(key, taken)| (Reverse(taken.job.priority), taken.job.open_since, *key));
        Ok(taken.into_iter().map(|(_, taken)| taken).collect())
    }

    async fn complete(
        &self,
        fence: Fence,
        outcome: LoggedOutcome,
        usage: Value,
        successors: Successors,
    ) -> Result<Fenced<Vec<JobId>>, PgJobQueueError> {
        self.locked(async |tx| {
            let Some(job) = fenced_in(tx, &fence).await? else {
                return Ok(Fenced::Stale);
            };
            let ids = insert_in(tx, successors.jobs, successors.edges).await?;
            if job.rerun {
                tx.execute(sql::RERUN, &[&job.key]).await?;
            } else {
                delete_in(tx, &[job.key]).await?;
            }
            log_ended_in(tx, &job, &fence, outcome, &usage).await?;
            Ok(Fenced::Accepted(ids))
        })
        .await
    }

    async fn fail(
        &self,
        fence: Fence,
        outcome: AttemptOutcome,
        usage: Value,
        retries: Retries,
    ) -> Result<Fenced<RetryDecision>, PgJobQueueError> {
        self.locked(async |tx| {
            let Some(job) = fenced_in(tx, &fence).await? else {
                return Ok(Fenced::Stale);
            };
            let decision = retries.decide(job.attempts.saturating_add(1));
            match decision {
                RetryDecision::Retry { delay } => {
                    tx.execute(sql::FAIL_RETRY, &[&job.key, &seconds(delay)])
                        .await?;
                }
                RetryDecision::Escalate => {
                    tx.execute(sql::FAIL_ESCALATE, &[&job.key]).await?;
                }
            }
            log_ended_in(tx, &job, &fence, LoggedOutcome::Attempt(outcome), &usage).await?;
            Ok(Fenced::Accepted(decision))
        })
        .await
    }

    async fn renew(
        &self,
        fences: Vec<Fence>,
        lease: Duration,
    ) -> Result<Vec<Fence>, PgJobQueueError> {
        let mut attempts = Vec::with_capacity(fences.len());
        let mut epochs = Vec::with_capacity(fences.len());
        for fence in &fences {
            if let Ok(epoch) = i64::try_from(fence.lease_epoch.0) {
                attempts.push(fence.attempt.0.clone());
                epochs.push(epoch);
            }
        }
        let mut renewed = HashSet::new();
        if !attempts.is_empty() {
            let object = self.pool.get().await.map_err(PgJobQueueError::Pool)?;
            let statement = object.prepare_cached(sql::RENEW).await.map_err(pg)?;
            let rows = object
                .query(&statement, &[&attempts, &epochs, &seconds(lease)])
                .await
                .map_err(pg)?;
            for row in &rows {
                let attempt: String = get(row, 0)?;
                let epoch: i64 = get(row, 1)?;
                renewed.insert((attempt, epoch));
            }
        }
        Ok(fences
            .into_iter()
            .filter(|fence| {
                !i64::try_from(fence.lease_epoch.0)
                    .is_ok_and(|epoch| renewed.contains(&(fence.attempt.0.clone(), epoch)))
            })
            .collect())
    }

    async fn expire(&self, retries: RetrySettings) -> Result<Vec<Expired>, PgJobQueueError> {
        {
            let object = self.pool.get().await.map_err(PgJobQueueError::Pool)?;
            let row = object.query_one(sql::ANY_EXPIRED, &[]).await.map_err(pg)?;
            if !get::<bool>(&row, 0)? {
                return Ok(Vec::new());
            }
        }
        let (kinds, maxima, default) = overrides(&retries);
        let rows = self
            .locked(async |tx| tx.query(sql::EXPIRE, &[&kinds, &maxima, &default]).await)
            .await?;
        rows.iter()
            .map(|row| {
                let exhausted: bool = get(row, 1)?;
                Ok(Expired {
                    job: job_id(get(row, 0)?),
                    expiry: if exhausted {
                        Expiry::Exhausted
                    } else {
                        Expiry::Reopened
                    },
                })
            })
            .collect()
    }

    async fn delete(&self, jobs: Vec<JobId>) -> Result<(), PgJobQueueError> {
        let keys = jobs.iter().map(job_key).collect::<Result<Vec<_>, _>>()?;
        self.locked(async |tx| delete_in(tx, &keys).await).await
    }

    async fn log_attempt(&self, record: AttemptRecord) -> Result<(), PgJobQueueError> {
        let job = job_key(&record.job)?;
        let issue = record
            .issue
            .as_ref()
            .map(|issue| to_bigint(issue.0, "issue"))
            .transpose()?;
        let epoch = to_bigint(record.lease_epoch.0, "lease_epoch")?;
        let executor = rows::holder_text(&record.executor)?;
        let usage = json_text(&record.usage);
        self.locked(async |tx| {
            tx.execute(
                sql::LOG_RECORD,
                &[
                    &job,
                    &record.project.0,
                    &issue,
                    &record.kind.as_str(),
                    &record.attempt.0,
                    &epoch,
                    &executor,
                    &record.started_at,
                    &record.ended_at,
                    &record.outcome.as_str(),
                    &usage,
                ],
            )
            .await?;
            Ok(())
        })
        .await
    }
}

/// A transaction of a [`PgJobQueue`], owning its pooled connection.
struct Tx {
    /// Always `Some` until `Drop` takes it.
    object: Option<Object>,
    /// Set from before `BEGIN` is sent until `COMMIT` or `ROLLBACK` succeeds.
    open: bool,
}

impl Drop for Tx {
    fn drop(&mut self) {
        if self.open
            && let Some(object) = self.object.take()
        {
            // Out of the pool for good: dropping the client closes its connection, the server
            // rolls back and releases the lock, and the pool gets its permit back.
            drop(Object::take(object));
        }
    }
}

impl Tx {
    /// A connection from `pool`, counted as open before anything is sent on it.
    async fn new(pool: &Pool) -> Result<Self, PgJobQueueError> {
        let object = pool.get().await.map_err(PgJobQueueError::Pool)?;
        Ok(Self {
            object: Some(object),
            open: true,
        })
    }

    fn object(&self) -> &Object {
        self.object
            .as_ref()
            .expect("the connection is taken only by Drop")
    }

    async fn batch(&self, text: &str) -> Result<(), PgJobQueueError> {
        self.object().batch_execute(text).await.map_err(pg)
    }

    async fn execute(
        &self,
        text: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<u64, PgJobQueueError> {
        let object = self.object();
        let statement = object.prepare_cached(text).await.map_err(pg)?;
        object.execute(&statement, params).await.map_err(pg)
    }

    async fn query(
        &self,
        text: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, PgJobQueueError> {
        let object = self.object();
        let statement = object.prepare_cached(text).await.map_err(pg)?;
        object.query(&statement, params).await.map_err(pg)
    }

    async fn query_one(
        &self,
        text: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Row, PgJobQueueError> {
        let object = self.object();
        let statement = object.prepare_cached(text).await.map_err(pg)?;
        object.query_one(&statement, params).await.map_err(pg)
    }

    async fn query_opt(
        &self,
        text: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Option<Row>, PgJobQueueError> {
        let object = self.object();
        let statement = object.prepare_cached(text).await.map_err(pg)?;
        object.query_opt(&statement, params).await.map_err(pg)
    }

    /// Ends the transaction after `result`: commit on success, rollback on an error that leaves
    /// the session healthy. Any other error, or a failed commit or rollback, leaves it open, so
    /// the drop takes the connection out of the pool.
    async fn finish<T>(mut self, result: Result<T, PgJobQueueError>) -> Result<T, PgJobQueueError> {
        match result {
            Ok(value) => {
                self.batch(sql::COMMIT).await?;
                self.open = false;
                Ok(value)
            }
            Err(error) => {
                if error.keeps_session() && self.batch(sql::ROLLBACK).await.is_ok() {
                    self.open = false;
                }
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{DELAY_MAX, millis, seconds};

    #[test]
    fn bounds_round_up_and_clamp() {
        assert_eq!(millis(Duration::from_nanos(1)), "1");
        assert_eq!(millis(Duration::from_micros(1500)), "2");
        assert_eq!(millis(Duration::MAX), i32::MAX.to_string());
        assert_eq!(millis(Duration::ZERO), "1");
    }

    #[test]
    fn delays_are_clamped() {
        assert_eq!(seconds(Duration::from_millis(50)), 0.05);
        assert_eq!(seconds(Duration::MAX), DELAY_MAX.as_secs_f64());
    }
}
