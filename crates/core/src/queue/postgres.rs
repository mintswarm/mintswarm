//! [`PgJobQueue`], the [`JobQueue`] in Postgres. Its SQL texts are all in `sql.rs`.
//!
//! Every locking primitive runs in a [`LockedTx`] (`locked.rs`), which owns its pooled
//! connection and sends `BEGIN`, `COMMIT` and `ROLLBACK` itself. An error that leaves the
//! session healthy rolls back and returns the connection to the pool; a transport error, a
//! failed `ROLLBACK` or a future dropped while the transaction is open takes the connection out
//! of the pool and closes it, so the server rolls back and releases the lock.

use std::cmp::Reverse;
use std::collections::HashSet;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Pool, PoolError};
use mintswarm_domain::ids::JobId;
use mintswarm_domain::item_dag::ItemKey;
use mintswarm_domain::job::{BlockReason, Executor, JobStatus};
use mintswarm_domain::plane::Fence;
use mintswarm_domain::queue::{
    AttemptFailure, AttemptRecord, Coalesced, Edge, EdgeEnd, Expired, Expiry, Fenced, Holder,
    JobQueue, Kind, LoggedOutcome, NewEdge, NewJob, NewJobScope, Retries, RetryDecision,
    RetrySettings, Successors, TakeFilter, Taken,
};
use serde_json::Value;
use tokio_postgres::error::SqlState;

use super::locked::{LockBounds, LockedTx, TxError, TxFailure};
use super::rows::{self, from_bigint, get, job_id, job_key, json_text, to_bigint};
use super::{DELAY_MAX, sql};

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
    /// A job of this kind cannot have the scope it was given: only a service job may lack a
    /// work item, and a plane-wide job has neither a work item nor a project, as no other job
    /// does.
    #[error("a {0} job cannot have that scope")]
    KindScope(Kind),
    /// A coalesce was asked for a job with no coalesce key.
    #[error("a {0} job with no coalesce key cannot be coalesced")]
    NoCoalesceKey(Kind),
    /// The coalesce key is held by a job of another kind.
    #[error("the coalesce key {key:?} is held by a {held} job")]
    CoalesceKind {
        /// The key.
        key: String,
        /// The kind of the job that holds it.
        held: Kind,
    },
    /// The take filter names an executor that takes no lease, or a runner job with no runner.
    #[error("a take cannot select {0}")]
    Filter(String),
    /// Another job already holds the coalesce key.
    #[error("another job holds the coalesce key {0:?}")]
    DuplicateCoalesceKey(String),
    /// A runner id that would read back as a plane instance.
    #[error("the runner id {0:?} would read back as a plane instance")]
    Holder(mintswarm_domain::ids::RunnerId),
    /// The database does not hold the queue's schema yet: the leader has not migrated it.
    #[error("the job queue's schema is not migrated yet")]
    NotMigrated,
    /// A value is out of the store's or the domain's range.
    #[error("a job queue value is out of range: {0}")]
    OutOfRange(String),
}

impl PgJobQueueError {
    /// Whether the call may succeed when retried as it is: true for [`Self::Lock`] only.
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Lock(_))
    }
}

impl From<TxError> for PgJobQueueError {
    fn from(error: TxError) -> Self {
        match error {
            TxError::Pool(error) => Self::Pool(error),
            TxError::Postgres(error) => Self::Postgres(error),
            TxError::Lock(error) => Self::Lock(error),
        }
    }
}

impl TxFailure for PgJobQueueError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Postgres(error) | Self::Lock(error) => error.code().is_some(),
            Self::Pool(_) => false,
            _ => true,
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
    bounds: LockBounds,
}

impl std::fmt::Debug for PgJobQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgJobQueue")
            .field("pool", &self.pool.status())
            .field("lock_wait_ms", &self.bounds.lock_wait())
            .field("idle_ms", &self.bounds.idle())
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
    project: Option<String>,
    issue: Option<i64>,
}

impl PgJobQueue {
    /// A queue on `pool`, whose database holds the job queue's tables, with the default lock
    /// wait and idle limit.
    pub fn new(pool: Pool) -> Self {
        Self {
            pool,
            bounds: LockBounds::default(),
        }
    }

    /// The queue's pool, for the plane's other stores that share its database.
    pub fn pool(&self) -> &Pool {
        &self.pool
    }

    /// The queue with a lock wait of `lock_wait` and an idle limit of `idle`, each rounded up to
    /// whole milliseconds, at least 1 and at most `i32::MAX`.
    #[must_use]
    pub fn with_lock_bounds(self, lock_wait: Duration, idle: Duration) -> Self {
        Self {
            bounds: LockBounds::new(lock_wait, idle),
            ..self
        }
    }

    /// The plane's clock, Postgres `now()`: the time `HeartbeatAck.plane_time` reports.
    pub async fn plane_time(&self) -> Result<SystemTime, PgJobQueueError> {
        let object = self.pool.get().await.map_err(PgJobQueueError::Pool)?;
        let row = object.query_one(sql::PLANE_TIME, &[]).await.map_err(pg)?;
        get(&row, 0)
    }

    /// Succeeds once the database holds the queue's schema, plane-wide jobs, the tables of the
    /// `20261204000000_github_status` and `20261206000000_job_log` migrations, and the
    /// `evaluate` and `sweep_commit` service kinds of `20261207000000_evaluate_jobs` included,
    /// and fails with [`PgJobQueueError::NotMigrated`] before that.
    pub async fn schema_ready(&self) -> Result<(), PgJobQueueError> {
        let object = self.pool.get().await.map_err(PgJobQueueError::Pool)?;
        let row = object.query_one(sql::SCHEMA_READY, &[]).await.map_err(pg)?;
        if get::<bool>(&row, 0)? {
            Ok(())
        } else {
            Err(PgJobQueueError::NotMigrated)
        }
    }

    /// Deletes the attempt log's rows that ended more than `retention`, in whole seconds, before
    /// the plane's clock, and returns how many it deleted. It takes no lock: the attempt log is
    /// append-only and never read for readiness.
    pub async fn prune_attempts(&self, retention: Duration) -> Result<u64, PgJobQueueError> {
        let whole_seconds = i64::try_from(retention.min(DELAY_MAX).as_secs())
            .map_err(|_| PgJobQueueError::OutOfRange(format!("retention {retention:?}")))?;
        let object = self.pool.get().await.map_err(PgJobQueueError::Pool)?;
        let statement = object
            .prepare_cached(sql::PRUNE_ATTEMPTS)
            .await
            .map_err(pg)?;
        let row = object
            .query_one(&statement, &[&whole_seconds])
            .await
            .map_err(pg)?;
        from_bigint(get(&row, 0)?, "pruned rows")
    }

    /// Re-opens the job holding coalesce key `key` when `retries` reads it as exhausted, whether
    /// it is `failed` by its last attempt or `open` after an expiry exhausted it: `attempts`
    /// goes back to 0 and it is not ready until `after` past the plane's clock, as a completion
    /// with `repeat_after` re-opens it. Returns its id, or `None` when no job holds the key or
    /// the holder is not exhausted, leased or cancelled. This keeps a plane-wide service job,
    /// which no escalation can be raised for, running.
    pub async fn repeat_exhausted(
        &self,
        key: &str,
        retries: Retries,
        after: Duration,
    ) -> Result<Option<JobId>, PgJobQueueError> {
        let max_attempts = i64::from(retries.max_attempts);
        self.locked(async |tx| {
            let row = tx
                .query_opt(
                    sql::REPEAT_EXHAUSTED,
                    &[&key, &max_attempts, &seconds(after)],
                )
                .await?;
            row.map(|row| get::<i64>(&row, 0).map(job_id)).transpose()
        })
        .await
    }

    /// Re-opens every job of `kind` that `retries` reads as exhausted, as
    /// [`PgJobQueue::repeat_exhausted`] does for one key, and returns their ids. Leased and
    /// cancelled jobs are left alone. This keeps a project's service jobs, which no escalation
    /// can be raised for, running.
    pub async fn repeat_exhausted_kind(
        &self,
        kind: Kind,
        retries: Retries,
        after: Duration,
    ) -> Result<Vec<JobId>, PgJobQueueError> {
        let max_attempts = i64::from(retries.max_attempts);
        self.locked(async |tx| {
            tx.query(
                sql::REPEAT_EXHAUSTED_KIND,
                &[&kind.as_str(), &max_attempts, &seconds(after)],
            )
            .await?
            .iter()
            .map(|row| get::<i64>(row, 0).map(job_id))
            .collect()
        })
        .await
    }

    /// Begins a [`LockedTx`] with the queue's lock wait and idle limit, for a caller that writes
    /// the queue and another store under the lock in one transaction and ends it with
    /// [`LockedTx::finish`].
    pub(crate) async fn begin_locked(&self) -> Result<LockedTx, PgJobQueueError> {
        Ok(LockedTx::begin(&self.pool, &self.bounds).await?)
    }

    /// [`JobQueue::coalesce`] in the caller's locked transaction `tx`, whose end writes it: no
    /// lock or notification of its own.
    pub(crate) async fn coalesce_in(
        tx: &LockedTx,
        job: NewJob,
    ) -> Result<Coalesced, PgJobQueueError> {
        let Some(key) = job.coalesce_key.clone() else {
            return Err(PgJobQueueError::NoCoalesceKey(job.kind));
        };
        let payload = json_text(&job.payload);
        let Some(row) = tx.query_opt(sql::COALESCE_FIND, &[&key]).await? else {
            let ids = insert_in(tx, vec![job], Vec::new()).await?;
            let id = ids
                .into_iter()
                .next()
                .ok_or_else(|| PgJobQueueError::OutOfRange("an insert gave no id".to_owned()))?;
            return Ok(Coalesced::Inserted(id));
        };
        let held_key: i64 = get(&row, 0)?;
        let held = rows::kind(&get::<String>(&row, 1)?)?;
        if held != job.kind {
            return Err(PgJobQueueError::CoalesceKind { key, held });
        }
        let id = job_id(held_key);
        let status = rows::status(&get::<String>(&row, 2)?)?;
        if status == JobStatus::Cancelled {
            return Ok(Coalesced::Unchanged(id));
        }
        tx.execute(
            sql::COALESCE_MERGE,
            &[&held_key, &payload, &seconds(job.delay)],
        )
        .await?;
        Ok(if status == JobStatus::Leased {
            Coalesced::Rerun(id)
        } else {
            Coalesced::Merged(id)
        })
    }

    /// Whether the number of `key` has a work item on the queue, read in the caller's locked
    /// transaction `tx`. A work item has a project and a number but no repository, so the
    /// answer is true only when `key`'s repository is `own`, the repository whose issues the
    /// project tracks, compared in ASCII lower case.
    pub(crate) async fn has_work_item_in(
        tx: &LockedTx,
        key: &ItemKey,
        own: &str,
    ) -> Result<bool, PgJobQueueError> {
        if !key.repository().eq_ignore_ascii_case(own) {
            return Ok(false);
        }
        let issue = to_bigint(key.issue().0, "issue")?;
        let row = tx
            .query_one(sql::HAS_WORK_ITEM, &[&key.project().0, &issue])
            .await?;
        get(&row, 0)
    }

    /// Runs `body` in one [`LockedTx`]: the prologue, the lock as the first statement that
    /// reads or writes, the clock reading the body stamps with, the body, the notification, and
    /// the commit, in that order.
    async fn locked<T>(
        &self,
        body: impl AsyncFnOnce(&LockedTx) -> Result<T, PgJobQueueError>,
    ) -> Result<T, PgJobQueueError> {
        let tx = LockedTx::begin(&self.pool, &self.bounds).await?;
        let result = body(&tx).await;
        tx.finish(result).await
    }
}

/// The work item, project and number columns of a new job.
async fn scope_columns(
    tx: &LockedTx,
    job: &NewJob,
) -> Result<(Option<i64>, Option<String>, Option<i64>), PgJobQueueError> {
    let plane_wide = matches!(job.scope, NewJobScope::Plane);
    if plane_wide != job.kind.plane_wide() {
        return Err(PgJobQueueError::KindScope(job.kind));
    }
    match &job.scope {
        NewJobScope::Plane => Ok((None, None, None)),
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
    tx: &LockedTx,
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
                _ => error.into(),
            })?;
        keys.push(get::<i64>(&row, 0)?);
    }
    for edge in &edges {
        let (Some(blocked), Some(blocker)) = (
            edge_end(tx, &keys, &edge.blocked).await?,
            edge_end(tx, &keys, &edge.blocker).await?,
        ) else {
            continue;
        };
        link_in(tx, blocked, blocker, edge.reason).await?;
    }
    Ok(keys.into_iter().map(job_id).collect())
}

/// The key of an edge's end, with `keys` the call's new jobs, or `None` for an
/// [`EdgeEnd::Live`] end whose job is absent, read in the open transaction.
async fn edge_end(
    tx: &LockedTx,
    keys: &[i64],
    end: &EdgeEnd,
) -> Result<Option<i64>, PgJobQueueError> {
    match end {
        EdgeEnd::Job(id) => job_key(id).map(Some),
        EdgeEnd::New(index) => Ok(Some(keys[*index])),
        EdgeEnd::Live(id) => {
            let key = job_key(id)?;
            let row = tx.query_one(sql::JOB_EXISTS, &[&key]).await?;
            Ok(get::<bool>(&row, 0)?.then_some(key))
        }
    }
}

/// Adds the edge "`blocked` blocked by `blocker`" in the open transaction, refusing a cycle.
async fn link_in(
    tx: &LockedTx,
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
            _ => error.into(),
        })?;
    Ok(())
}

/// Deletes the jobs `keys` in the open transaction, with every work item left with no job, and
/// gives a new `open_since` to every job left with no blocker.
async fn delete_in(tx: &LockedTx, keys: &[i64]) -> Result<(), PgJobQueueError> {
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
async fn fenced_in(tx: &LockedTx, fence: &Fence) -> Result<Option<FencedJob>, PgJobQueueError> {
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
    tx: &LockedTx,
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

    async fn coalesce(&self, job: NewJob) -> Result<Coalesced, PgJobQueueError> {
        if job.coalesce_key.is_none() {
            return Err(PgJobQueueError::NoCoalesceKey(job.kind));
        }
        self.locked(async |tx| Self::coalesce_in(tx, job).await)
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
        let selected: Option<Vec<String>> = filter
            .kinds
            .as_ref()
            .map(|kinds| kinds.iter().map(|kind| kind.as_str().to_owned()).collect());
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
                        &selected,
                    ],
                )
                .await
                .map_err(Into::into)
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
            let reopened = match successors.repeat_after {
                _ if job.rerun => {
                    tx.execute(sql::RERUN, &[&job.key]).await?;
                    true
                }
                Some(delay) => {
                    tx.execute(sql::REPEAT, &[&job.key, &seconds(delay)])
                        .await?;
                    true
                }
                None => {
                    delete_in(tx, &[job.key]).await?;
                    false
                }
            };
            if reopened && let Some(carry) = &successors.carry {
                let base = json_text(&carry.base);
                let taken = json_text(&carry.taken);
                tx.execute(sql::CARRY, &[&job.key, &base, &taken]).await?;
            }
            log_ended_in(tx, &job, &fence, outcome, &usage).await?;
            Ok(Fenced::Accepted(ids))
        })
        .await
    }

    async fn fail(
        &self,
        fence: Fence,
        outcome: impl Into<AttemptFailure> + Send,
        usage: Value,
        retries: Retries,
    ) -> Result<Fenced<RetryDecision>, PgJobQueueError> {
        let AttemptFailure {
            outcome,
            retry_after,
        } = outcome.into();
        self.locked(async |tx| {
            let Some(job) = fenced_in(tx, &fence).await? else {
                return Ok(Fenced::Stale);
            };
            let decision = retries.decide_after(job.attempts.saturating_add(1), retry_after);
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
            .locked(async |tx| {
                tx.query(sql::EXPIRE, &[&kinds, &maxima, &default])
                    .await
                    .map_err(Into::into)
            })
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
                    &record.project.as_ref().map(|project| project.0.clone()),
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{DELAY_MAX, seconds};

    #[test]
    fn delays_are_clamped() {
        assert_eq!(seconds(Duration::from_millis(50)), 0.05);
        assert_eq!(seconds(Duration::MAX), DELAY_MAX.as_secs_f64());
    }
}
