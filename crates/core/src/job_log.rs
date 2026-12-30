//! The job log (design §5.3 of #155, #231, #234): the plane's single append-only history log,
//! in the `job_log` table the embedded migration tree creates. Every row is an event about a
//! job, a runner or both, from a runner's outbox or from the plane itself: a job event names its
//! job, a runner-level event names its runner and no job. An observer's event is runner-level,
//! with the runner's own job id in `runner_job`.
//!
//! - **Sequencing.** Every row's `item_seq` is a UUIDv7 from one sequence across the whole log.
//!   Each append locks the one-row `job_log_head` `FOR UPDATE` as the last lock of its
//!   transaction: after the job queue's lock and every row lock, then the facts table's
//!   `facts_head` when the transaction appends facts ([`crate::facts`]), then the head. It takes
//!   the id after the head's with [`next_id`], inserts and advances the head.
//!   A second appender waits for the first to commit and then gets a later id, so `item_seq`
//!   order is commit order. A locked transaction of the job queue appends the rows of its
//!   interaction changes as one batch, and the events a locked write makes about its job as
//!   another, each with consecutive ids. The head is never pruned, so the sequence stays monotonic whatever
//!   retention deletes.
//! - **Dedupe.** A runner's event is unique on its outbox position: `runner_id`, `outbox_epoch`
//!   and `runner_seq`. Storing a position again leaves the one row and reports
//!   [`Appended::Duplicate`] with its `item_seq`.
//! - **Acknowledgement.** `job_log_acks` keeps, per runner and outbox epoch, the highest
//!   `runner_seq` below which every seq is committed: a conditional upsert moves it only to the
//!   next seq, in the transaction that commits that seq, so it never covers a rolled-back event.
//! - **Notification.** A stored event sends `NOTIFY msw_job_log` with `<job_id>:<item_seq>`
//!   ([`Notification`]) in the appending transaction, which Postgres delivers only on commit.
//!   A runner-level event has no job id, so its payload is `:<item_seq>`.
//! - **Retention.** [`PgJobLog::prune`] folds each (job, attempt) whose newest event is older
//!   than the cut into one `job_log_summaries` row, in one statement, and deletes its events.
//!   Runner-level events are never folded.
//! - **Reading.** [`PgJobLog::events`] reads a job's events of one kind back, in `item_seq`
//!   order.
//! - **Answer limit.** Every call of the log waits for each answer no longer than its lock wait
//!   and the queue's answer margin; the prune waits the longer limit. A missing answer is
//!   [`PgJobLogError::Unanswered`] and closes the connection. A commit of
//!   [`PgJobLog::append`], or the prune, that got no answer may have happened
//!   ([`PgJobLogError::may_have_committed`]).

#[cfg(all(test, feature = "pg-tests"))]
mod in_tx_test;
#[cfg(all(test, feature = "pg-tests"))]
mod unanswered_test;

use std::fmt;
use std::str::FromStr;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Pool, PoolError};
use mintswarm_domain::ids::{AttemptId, IssueNumber, LeaseEpoch, ProjectId, RunnerId};
use tokio_postgres::Statement;
use uuid::Uuid;

use crate::limited::{AnswerLimit, Ending, LimitedTx, SessionFailure};
use crate::queue::{
    LOCK_IDLE_DEFAULT, LimitedClient, LockBounds, StatementError, TxError, Unanswered,
};
use crate::watch::{WatchError, next_id};

/// The channel every stored event is notified on.
pub const CHANNEL: &str = "msw_job_log";

/// How long [`PgJobLog::append`] waits for the head lock by default: five seconds.
pub const DEFAULT_LOCK_WAIT: Duration = Duration::from_secs(5);

/// The transaction's isolation level, read before anything is written.
const ISOLATION: &str = "SELECT current_setting('transaction_isolation')";

/// The isolation level every applying transaction must run at.
const READ_COMMITTED: &str = "read committed";

/// Locks the head row and reads the newest `item_seq` ever given.
const LOCK_HEAD: &str = "SELECT item_seq FROM mintswarm.job_log_head FOR UPDATE";

/// Stores one event, unless its outbox position is already stored.
const INSERT: &str = "INSERT INTO mintswarm.job_log \
     (item_seq, job_id, project_id, issue, attempt, lease_epoch, runner_id, outbox_epoch, \
      runner_seq, at, kind, body, runner_job) \
     VALUES ($1::uuid, $2::bigint, $3::text, $4::bigint, $5::text, $6::bigint, $7::text, \
             $8::text, $9::bigint, $10::timestamptz, $11::text, $12::bytea, $13::text) \
     ON CONFLICT (runner_id, outbox_epoch, runner_seq) DO NOTHING \
     RETURNING item_seq";

/// The `item_seq` of the event stored at an outbox position.
const STORED: &str = "SELECT item_seq FROM mintswarm.job_log \
     WHERE runner_id = $1::text AND outbox_epoch = $2::text AND runner_seq = $3::bigint";

/// Advances the head to `$1`.
const ADVANCE_HEAD: &str = "UPDATE mintswarm.job_log_head SET item_seq = $1::uuid";

/// Notifies a stored event, with its `<job_id>:<item_seq>` payload as `$1`.
const NOTIFY: &str = "SELECT pg_notify('msw_job_log', $1::text)";

/// Stores one plane event per interaction change, advances the head and notifies each stored event,
/// in one statement: the `item_seq`s `$1`, ascending, with the jobs `$2` and the row kinds `$3` at
/// the same places, and the last `item_seq` as `$4`. The project and the issue come from the
/// interaction's record.
const APPEND_INTERACTIONS: &str = "WITH added AS (\
         SELECT * FROM unnest($1::uuid[], $2::bigint[], $3::text[]) AS a(item_seq, job_id, kind)), \
     stored AS (\
         INSERT INTO mintswarm.job_log (item_seq, job_id, project_id, issue, kind, body) \
         SELECT a.item_seq, a.job_id, i.project_id, i.issue, a.kind, ''::bytea \
         FROM added a LEFT JOIN mintswarm.interactions i ON i.job_id = a.job_id), \
     head AS (UPDATE mintswarm.job_log_head SET item_seq = $4::uuid) \
     SELECT pg_notify('msw_job_log', o.job_id || ':' || o.item_seq) \
     FROM (SELECT a.job_id, a.item_seq FROM added a ORDER BY a.item_seq) o";

/// Stores one plane event of one job per entry of `$1`, the `item_seq`s, ascending, with the kinds
/// `$2` and the bodies `$3` at the same places, advances the head and notifies each stored event, in
/// one statement. `$4` is the job, `$5` its project, `$6` its issue, `$7` the attempt, `$8` the lease
/// epoch and `$9` the last `item_seq`.
const APPEND_PLANE: &str = "WITH added AS (\
         SELECT * FROM unnest($1::uuid[], $2::text[], $3::bytea[]) AS a(item_seq, kind, body)), \
     stored AS (\
         INSERT INTO mintswarm.job_log \
         (item_seq, job_id, project_id, issue, attempt, lease_epoch, kind, body) \
         SELECT a.item_seq, $4::bigint, $5::text, $6::bigint, $7::text, $8::bigint, a.kind, a.body \
         FROM added a), \
     head AS (UPDATE mintswarm.job_log_head SET item_seq = $9::uuid) \
     SELECT pg_notify('msw_job_log', $4::bigint || ':' || o.item_seq) \
     FROM (SELECT a.item_seq FROM added a ORDER BY a.item_seq) o";

/// Moves the watermark of runner `$1`, outbox epoch `$2` to seq `$3` when `$3` is the next seq:
/// 1 with no row, the stored seq plus one otherwise.
const WATERMARK: &str = "INSERT INTO mintswarm.job_log_acks (runner_id, outbox_epoch, acked_seq) \
     SELECT $1::text, $2::text, $3::bigint \
     WHERE $3::bigint = 1 OR EXISTS (SELECT 1 FROM mintswarm.job_log_acks \
         WHERE runner_id = $1::text AND outbox_epoch = $2::text) \
     ON CONFLICT (runner_id, outbox_epoch) DO UPDATE SET acked_seq = EXCLUDED.acked_seq \
     WHERE mintswarm.job_log_acks.acked_seq = EXCLUDED.acked_seq - 1";

/// The watermark of runner `$1`, outbox epoch `$2`.
const ACKED: &str = "SELECT acked_seq FROM mintswarm.job_log_acks \
     WHERE runner_id = $1::text AND outbox_epoch = $2::text";

/// Folds every (job, attempt) whose newest event is older than `$1` into its summary row and
/// deletes its events, in one statement, and gives the rows deleted and the summaries written.
/// Only the rows the delete removes feed the summary. Runner-level rows, which have no job, are
/// left alone.
const PRUNE: &str = "WITH aged AS (\
         SELECT job_id, attempt FROM mintswarm.job_log WHERE job_id IS NOT NULL \
         GROUP BY job_id, attempt HAVING max(recorded_at) < $1::timestamptz), \
     del AS (\
         DELETE FROM mintswarm.job_log l USING aged a \
         WHERE l.job_id = a.job_id AND l.attempt IS NOT DISTINCT FROM a.attempt \
           AND l.recorded_at < $1::timestamptz \
         RETURNING l.job_id, l.attempt, l.project_id, l.issue, l.kind, l.item_seq, \
                   l.recorded_at), \
     agg AS (\
         SELECT job_id, attempt, max(project_id) AS project_id, max(issue) AS issue, \
                count(*) AS events, \
                (array_agg(item_seq ORDER BY item_seq))[1] AS first_item_seq, \
                (array_agg(item_seq ORDER BY item_seq DESC))[1] AS last_item_seq, \
                min(recorded_at) AS first_recorded_at, max(recorded_at) AS last_recorded_at \
         FROM del GROUP BY job_id, attempt), \
     per_kind AS (\
         SELECT job_id, attempt, kind, count(*) AS n FROM del GROUP BY job_id, attempt, kind), \
     kinds AS (\
         SELECT job_id, attempt, jsonb_object_agg(kind, n) AS kinds \
         FROM per_kind GROUP BY job_id, attempt), \
     up AS (\
         INSERT INTO mintswarm.job_log_summaries \
           (job_id, attempt, project_id, issue, events, kinds, first_item_seq, last_item_seq, \
            first_recorded_at, last_recorded_at, folded_at) \
         SELECT g.job_id, g.attempt, g.project_id, g.issue, g.events, k.kinds, \
                g.first_item_seq, g.last_item_seq, g.first_recorded_at, g.last_recorded_at, \
                statement_timestamp() \
         FROM agg g JOIN kinds k \
           ON k.job_id = g.job_id AND k.attempt IS NOT DISTINCT FROM g.attempt \
         ON CONFLICT (job_id, (coalesce(attempt, ''))) DO UPDATE SET \
           project_id = coalesce(mintswarm.job_log_summaries.project_id, EXCLUDED.project_id), \
           issue = coalesce(mintswarm.job_log_summaries.issue, EXCLUDED.issue), \
           events = mintswarm.job_log_summaries.events + EXCLUDED.events, \
           kinds = (SELECT jsonb_object_agg(e.k, e.t) FROM (SELECT x.k, sum(x.v::bigint) AS t \
                    FROM (SELECT * FROM jsonb_each_text(mintswarm.job_log_summaries.kinds) \
                          UNION ALL SELECT * FROM jsonb_each_text(EXCLUDED.kinds)) x(k, v) \
                    GROUP BY x.k) e), \
           first_item_seq = least(mintswarm.job_log_summaries.first_item_seq, \
                                  EXCLUDED.first_item_seq), \
           last_item_seq = greatest(mintswarm.job_log_summaries.last_item_seq, \
                                    EXCLUDED.last_item_seq), \
           first_recorded_at = least(mintswarm.job_log_summaries.first_recorded_at, \
                                     EXCLUDED.first_recorded_at), \
           last_recorded_at = greatest(mintswarm.job_log_summaries.last_recorded_at, \
                                       EXCLUDED.last_recorded_at), \
           folded_at = EXCLUDED.folded_at \
         RETURNING 1) \
     SELECT (SELECT count(*) FROM del), (SELECT count(*) FROM up)";

/// Every event of job `$1` of kind `$2`, in `item_seq` order.
const EVENTS: &str = "SELECT item_seq, job_id, project_id, issue, at, recorded_at, kind, body \
     FROM mintswarm.job_log WHERE job_id = $1::bigint AND kind = $2::text ORDER BY item_seq";

/// Why a [`PgJobLog`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum PgJobLogError {
    /// No connection could be taken from the pool.
    #[error("no connection to the job log database")]
    Pool(#[source] PoolError),
    /// The database refused a statement, or the connection failed; a lock wait that ran out
    /// too.
    #[error("the job log database failed")]
    Query(#[source] tokio_postgres::Error),
    /// The database did not answer in time, and the connection is closed. A commit, or the
    /// prune, may have happened all the same ([`PgJobLogError::may_have_committed`]).
    #[error(transparent)]
    Unanswered(Unanswered),
    /// The applying transaction does not run at READ COMMITTED; nothing was written.
    #[error("the job log needs a read committed transaction, not {found}")]
    Isolation {
        /// The isolation level the transaction runs at.
        found: String,
    },
    /// A value the log cannot store: an unsigned number above `i64::MAX`, an empty attempt or
    /// runner job, or a cut before the epoch. Refused before any statement runs.
    #[error("{0} cannot be stored in the job log")]
    OutOfRange(&'static str),
    /// No `item_seq` can follow the head's.
    #[error("cannot make the next item_seq")]
    Id(#[source] WatchError),
    /// The event's outbox position conflicted with a row that was gone when read, twice.
    #[error("the job log's outbox position conflicts with no stored row")]
    Conflict,
    /// A notification payload that is not `<job_id>:<item_seq>` or `:<item_seq>`.
    #[error("invalid job log notification `{0}`")]
    Payload(String),
    /// The event names neither a job nor a runner. Refused before any statement runs.
    #[error("a job log event must name a job or a runner")]
    NoSubject,
}

impl PgJobLogError {
    /// Whether what the call sent may have been committed all the same: true only for a commit,
    /// or a write outside a transaction, that got no answer.
    pub fn may_have_committed(&self) -> bool {
        matches!(self, Self::Unanswered(error) if error.may_have_committed())
    }
}

impl SessionFailure for PgJobLogError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Query(error) => error.code().is_some(),
            Self::Pool(_) | Self::Unanswered(_) => false,
            _ => true,
        }
    }
}

impl From<StatementError> for PgJobLogError {
    fn from(error: StatementError) -> Self {
        match error {
            StatementError::Postgres(error) => Self::Query(error),
            StatementError::Unanswered(error) => Self::Unanswered(error),
        }
    }
}

impl From<PgJobLogError> for TxError {
    /// The database's errors as a [`StatementError`]'s; any other is [`TxError::LogId`].
    fn from(error: PgJobLogError) -> Self {
        match error {
            PgJobLogError::Query(error) => StatementError::Postgres(error).into(),
            PgJobLogError::Unanswered(error) => Self::Unanswered(error),
            error => Self::LogId(error.to_string()),
        }
    }
}

/// Where an event comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// A runner's event, at its outbox position.
    Runner {
        /// The runner.
        runner_id: RunnerId,
        /// The runner's outbox epoch, as on the wire.
        outbox_epoch: String,
        /// The event's position in the runner's outbox, from 1.
        runner_seq: u64,
    },
    /// An event the plane writes itself; never deduplicated.
    Plane {
        /// The runner the event is about, when it is about one.
        runner: Option<RunnerId>,
    },
}

/// An event to append.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewEvent {
    /// The job queue's job (`jobs.id`) the event belongs to, or `None` for a runner-level event.
    /// The log keeps it after the job is gone.
    pub job_id: Option<i64>,
    /// The job's project, when it has one.
    pub project_id: Option<ProjectId>,
    /// The job's tracker number, when it has one.
    pub issue: Option<IssueNumber>,
    /// The attempt the event belongs to; never empty.
    pub attempt: Option<AttemptId>,
    /// The attempt's lease epoch, when known.
    pub lease_epoch: Option<LeaseEpoch>,
    /// Where the event comes from.
    pub source: Source,
    /// When the source says the event happened.
    pub at: Option<SystemTime>,
    /// The event's kind.
    pub kind: String,
    /// The event's body, stored as received.
    pub body: Vec<u8>,
    /// The runner's own job id for an observed event, which has no plane job; never empty.
    pub runner_job: Option<String>,
}

/// Events the plane writes about one job, appended together by [`PgJobLog::append_plane_in`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobEvents {
    /// The job queue's job (`jobs.id`) the events belong to.
    pub job_id: i64,
    /// The job's project, when it has one.
    pub project_id: Option<ProjectId>,
    /// The job's tracker number, when it has one.
    pub issue: Option<IssueNumber>,
    /// The attempt the events belong to; never empty.
    pub attempt: Option<AttemptId>,
    /// The attempt's lease epoch, when known.
    pub lease_epoch: Option<LeaseEpoch>,
    /// The kind and the body of each event, in the order they are stored.
    pub events: Vec<(String, Vec<u8>)>,
}

/// What an append did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Appended {
    /// The event was stored under `item_seq`, and notified.
    Stored {
        /// The event's place in the log.
        item_seq: Uuid,
    },
    /// The event's outbox position was already stored, under `item_seq`; nothing was written
    /// or notified.
    Duplicate {
        /// The stored event's place in the log.
        item_seq: Uuid,
    },
}

impl Appended {
    /// The `item_seq` of the stored event, new or earlier.
    pub fn item_seq(self) -> Uuid {
        match self {
            Self::Stored { item_seq } | Self::Duplicate { item_seq } => item_seq,
        }
    }
}

/// An event as the log keeps it, read back by [`PgJobLog::events`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoggedEvent {
    /// The event's place in the log.
    pub item_seq: Uuid,
    /// The job the event belongs to.
    pub job_id: i64,
    /// The job's project, when the event names one.
    pub project_id: Option<ProjectId>,
    /// The job's tracker number, when the event names one.
    pub issue: Option<IssueNumber>,
    /// When the source says the event happened.
    pub at: Option<SystemTime>,
    /// When the log stored the event.
    pub recorded_at: SystemTime,
    /// The event's kind.
    pub kind: String,
    /// The event's body, as stored.
    pub body: Vec<u8>,
}

/// What a retention run did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pruned {
    /// The events deleted.
    pub deleted: u64,
    /// The summary rows written, new or merged.
    pub summaries: u64,
}

/// One `msw_job_log` notification: the job and the `item_seq` of a stored event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Notification {
    /// The job the event belongs to, or `None` for a runner-level event.
    pub job_id: Option<i64>,
    /// The event's place in the log.
    pub item_seq: Uuid,
}

impl Notification {
    /// Reads a `<job_id>:<item_seq>` payload: a decimal job id, empty for a runner-level event,
    /// and a hyphenated UUID.
    pub fn parse(payload: &str) -> Result<Self, PgJobLogError> {
        let invalid = || PgJobLogError::Payload(payload.to_owned());
        let (job, seq) = payload.split_once(':').ok_or_else(invalid)?;
        let job_id = if job.is_empty() {
            None
        } else {
            Some(i64::from_str(job).map_err(|_| invalid())?)
        };
        if seq.len() != 36 {
            return Err(invalid());
        }
        let item_seq = Uuid::try_parse(seq).map_err(|_| invalid())?;
        Ok(Self { job_id, item_seq })
    }
}

impl fmt::Display for Notification {
    /// Writes the payload, `<job_id>:<item_seq>`, with an empty job id when there is none.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.job_id {
            Some(job_id) => write!(f, "{job_id}:{}", self.item_seq),
            None => write!(f, ":{}", self.item_seq),
        }
    }
}

/// `value` as a `bigint`, or [`PgJobLogError::OutOfRange`] naming `what` above `i64::MAX`.
fn to_bigint(value: u64, what: &'static str) -> Result<i64, PgJobLogError> {
    i64::try_from(value).map_err(|_| PgJobLogError::OutOfRange(what))
}

/// A runner's outbox position, ready to bind.
struct Position<'a> {
    runner_id: &'a str,
    outbox_epoch: &'a str,
    runner_seq: i64,
}

impl<'a> Position<'a> {
    fn new(
        runner_id: &'a RunnerId,
        outbox_epoch: &'a str,
        runner_seq: u64,
    ) -> Result<Self, PgJobLogError> {
        Ok(Self {
            runner_id: &runner_id.0,
            outbox_epoch,
            runner_seq: to_bigint(runner_seq, "runner_seq")?,
        })
    }
}

/// Fails with [`PgJobLogError::Isolation`] unless `tx` runs at READ COMMITTED.
async fn check_isolation(tx: &LimitedTx) -> Result<(), PgJobLogError> {
    let found: String = tx.query_one(ISOLATION, &[]).await?.get(0);
    if found == READ_COMMITTED {
        Ok(())
    } else {
        Err(PgJobLogError::Isolation { found })
    }
}

/// Locks the head row and gives the newest `item_seq` ever given.
async fn lock_head(tx: &LimitedTx) -> Result<Option<Uuid>, PgJobLogError> {
    Ok(tx.query_one(LOCK_HEAD, &[]).await?.get(0))
}

/// Moves the watermark of `position` to its seq when that is the next one.
async fn watermark(tx: &LimitedTx, position: &Position<'_>) -> Result<(), PgJobLogError> {
    tx.execute(
        WATERMARK,
        &[
            &position.runner_id,
            &position.outbox_epoch,
            &position.runner_seq,
        ],
    )
    .await?;
    Ok(())
}

/// Locks the head row with `lock`, [`LOCK_HEAD`] prepared on `client`, and gives the `count`
/// `item_seq`s that follow it, ascending.
async fn lock_and_count(
    client: &LimitedClient,
    lock: &Statement,
    count: usize,
) -> Result<Vec<Uuid>, PgJobLogError> {
    let mut last: Option<Uuid> = client.query_one(lock, &[]).await?.get(0);
    let mut seqs = Vec::with_capacity(count);
    for _ in 0..count {
        let item_seq = next_id(last).map_err(PgJobLogError::Id)?;
        seqs.push(item_seq);
        last = Some(item_seq);
    }
    Ok(seqs)
}

/// Appends one plane event with no body per entry of `rows`, a job and a row kind, in order, in the
/// transaction open on `client`. Each names its interaction's project and issue, from the record
/// written with the job. No rows send no statement and lock nothing.
///
/// The contract is [`PgJobLog::append_in`]'s, with two differences:
///
/// 1. The transaction must be READ COMMITTED, which is not checked: the one caller,
///    [`LockedTx::finish`](crate::queue::LockedTx::finish), began it so itself.
/// 2. The rows are stored, the head moved and the notifications sent in one statement, so the
///    head row is locked for two round trips whatever the number of rows. Both statements are
///    prepared before the lock.
///
/// The head lock is the last lock of the transaction: the queue lock and any row locks come
/// first, then `facts_head` if the transaction appends facts, then the head, and the caller takes
/// no other one before it commits. Commit or rollback is the caller's.
pub(crate) async fn append_interactions_in(
    client: &LimitedClient,
    rows: &[(i64, &'static str)],
) -> Result<(), TxError> {
    if rows.is_empty() {
        return Ok(());
    }
    let lock = client.prepare_cached(LOCK_HEAD).await?;
    let append = client.prepare_cached(APPEND_INTERACTIONS).await?;
    let seqs = lock_and_count(client, &lock, rows.len()).await?;
    let last = seqs.last();
    let (jobs, kinds): (Vec<i64>, Vec<&str>) = rows.iter().copied().unzip();
    client
        .execute(&append, &[&seqs, &jobs, &kinds, &last])
        .await?;
    Ok(())
}

/// The job log over one database.
#[derive(Clone, Debug)]
pub struct PgJobLog {
    pool: Pool,
    /// The lock wait of [`PgJobLog::append`], and every answer limit of the log.
    bounds: LockBounds,
}

impl PgJobLog {
    /// The log over `pool`'s database, whose own-transaction appends wait at most
    /// [`DEFAULT_LOCK_WAIT`] for the head lock. Each answer is waited for no longer than that
    /// lock wait and the queue's answer margin, and the prune's no longer than the longer limit.
    pub fn new(pool: Pool) -> Self {
        Self {
            pool,
            bounds: LockBounds::new(DEFAULT_LOCK_WAIT, LOCK_IDLE_DEFAULT),
        }
    }

    /// The log whose own-transaction appends wait at most `lock_wait`, rounded up to whole
    /// milliseconds and at least 1, for the head lock, with the answer limits that follow.
    #[must_use]
    pub fn with_lock_wait(self, lock_wait: Duration) -> Self {
        Self {
            bounds: self.bounds.with_limits(lock_wait, LOCK_IDLE_DEFAULT),
            ..self
        }
    }

    /// The log under `bounds`, for the tests that shorten its limits or end its waits early.
    #[cfg(all(test, feature = "pg-tests"))]
    pub(crate) fn with_bounds(self, bounds: LockBounds) -> Self {
        Self { bounds, ..self }
    }

    /// Appends `event` in the caller's transaction `tx`.
    ///
    /// The contract:
    ///
    /// 1. `tx` must be READ COMMITTED. The first statement reads the level and returns
    ///    [`PgJobLogError::Isolation`] for any other, without writing: under REPEATABLE READ the
    ///    head lock would fail whenever another append committed first, and the duplicate
    ///    check would read a stale snapshot.
    /// 2. A `runner_seq`, `issue` or `lease_epoch` above `i64::MAX`, and an empty attempt or
    ///    runner job, return [`PgJobLogError::OutOfRange`], and an event with neither a job nor
    ///    a runner [`PgJobLogError::NoSubject`], before any statement runs.
    /// 3. The head lock is the last lock `tx` takes, and `facts_head` the only one that may come
    ///    just before it. A caller takes the job queue's transaction advisory lock and its row
    ///    locks first; if it appends facts, it does so after every other locking statement and
    ///    immediately before its first call that takes the head, with no other lock between
    ///    them; and it takes no further lock before it commits. The lock order is therefore the
    ///    queue lock and any row locks, then `facts_head`, then the head row.
    /// 4. In order: the head row is locked, the next `item_seq` made after it, and the event
    ///    inserted unless its outbox position is stored; under the head lock that check sees
    ///    only committed rows. A stored event advances the head and notifies `msw_job_log`
    ///    with `<job_id>:<item_seq>`, the job id empty for a runner-level event; a duplicate
    ///    reports the stored `item_seq` and leaves the head and the channel alone. For a
    ///    runner's event, stored or duplicate, the watermark then moves to its seq if that is
    ///    the next one.
    /// 5. Commit or rollback is the caller's: nothing is visible, notified or acknowledged
    ///    before the commit, and a rollback leaves no trace.
    pub(crate) async fn append_in(
        tx: &LimitedTx,
        event: NewEvent,
    ) -> Result<Appended, PgJobLogError> {
        let position = match &event.source {
            Source::Runner {
                runner_id,
                outbox_epoch,
                runner_seq,
            } => Some(Position::new(runner_id, outbox_epoch, *runner_seq)?),
            Source::Plane { .. } => None,
        };
        let plane_runner = match &event.source {
            Source::Plane { runner } => runner.as_ref().map(|r| r.0.as_str()),
            Source::Runner { .. } => None,
        };
        if event.job_id.is_none() && position.is_none() && plane_runner.is_none() {
            return Err(PgJobLogError::NoSubject);
        }
        let issue = event
            .issue
            .as_ref()
            .map(|issue| to_bigint(issue.0, "issue"))
            .transpose()?;
        let lease_epoch = event
            .lease_epoch
            .as_ref()
            .map(|epoch| to_bigint(epoch.0, "lease_epoch"))
            .transpose()?;
        if event.attempt.as_ref().is_some_and(|a| a.0.is_empty()) {
            return Err(PgJobLogError::OutOfRange("an empty attempt"));
        }
        if event.runner_job.as_ref().is_some_and(String::is_empty) {
            return Err(PgJobLogError::OutOfRange("an empty runner job"));
        }
        check_isolation(tx).await?;
        let head = lock_head(tx).await?;
        let item_seq = next_id(head).map_err(PgJobLogError::Id)?;
        let project_id = event.project_id.as_ref().map(|p| p.0.as_str());
        let attempt = event.attempt.as_ref().map(|a| a.0.as_str());
        let (runner_id, outbox_epoch, runner_seq) = match &position {
            Some(p) => (Some(p.runner_id), Some(p.outbox_epoch), Some(p.runner_seq)),
            None => (plane_runner, None, None),
        };
        // A conflicting row deleted by a prune between the insert and the read is gone, so
        // the insert is tried once more and stores the event.
        let mut appended = None;
        for _ in 0..2 {
            let inserted = tx
                .query_opt(
                    INSERT,
                    &[
                        &item_seq,
                        &event.job_id,
                        &project_id,
                        &issue,
                        &attempt,
                        &lease_epoch,
                        &runner_id,
                        &outbox_epoch,
                        &runner_seq,
                        &event.at,
                        &event.kind,
                        &event.body,
                        &event.runner_job,
                    ],
                )
                .await?;
            if inserted.is_some() {
                appended = Some(Appended::Stored { item_seq });
                break;
            }
            let Some(p) = &position else { break };
            let stored = tx
                .query_opt(STORED, &[&p.runner_id, &p.outbox_epoch, &p.runner_seq])
                .await?;
            if let Some(row) = stored {
                appended = Some(Appended::Duplicate {
                    item_seq: row.get(0),
                });
                break;
            }
        }
        let Some(appended) = appended else {
            return Err(PgJobLogError::Conflict);
        };
        if let Appended::Stored { item_seq } = appended {
            tx.execute(ADVANCE_HEAD, &[&item_seq]).await?;
            let payload = Notification {
                job_id: event.job_id,
                item_seq,
            }
            .to_string();
            tx.execute(NOTIFY, &[&payload]).await?;
        }
        if let Some(p) = &position {
            watermark(tx, p).await?;
        }
        Ok(appended)
    }

    /// Appends `events`, any number of plane events about one job, in order, in the transaction
    /// open on `client`, the connection of a locked transaction of the job queue. No events send no
    /// statement and lock nothing.
    ///
    /// The contract is [`PgJobLog::append_in`]'s: READ COMMITTED only, checked; an issue or a lease
    /// epoch above `i64::MAX` and an empty attempt refused before any statement runs; the head lock
    /// the last lock of the transaction; commit or rollback left to the caller. So the caller holds
    /// the queue's lock, has made all its other writes before the call, appends its facts, if any,
    /// immediately before it, and takes no other lock before it commits: the queue lock and any
    /// row locks, then `facts_head`, then the head. The rows are stored, the head moved and the notifications sent in one
    /// statement after the head lock, whatever the number of events, and both are prepared before
    /// it.
    pub(crate) async fn append_plane_in(
        client: &LimitedClient,
        events: &JobEvents,
    ) -> Result<(), PgJobLogError> {
        if events.events.is_empty() {
            return Ok(());
        }
        let bigint = |value: Option<u64>, what| value.map(|v| to_bigint(v, what)).transpose();
        let issue = bigint(events.issue.as_ref().map(|issue| issue.0), "issue")?;
        let epoch = events.lease_epoch.as_ref().map(|epoch| epoch.0);
        let lease_epoch = bigint(epoch, "lease_epoch")?;
        let attempt = events.attempt.as_ref().map(|attempt| attempt.0.as_str());
        if attempt.is_some_and(str::is_empty) {
            return Err(PgJobLogError::OutOfRange("an empty attempt"));
        }
        let found: String = client.query_one(ISOLATION, &[]).await?.get(0);
        if found != READ_COMMITTED {
            return Err(PgJobLogError::Isolation { found });
        }
        let lock = client.prepare_cached(LOCK_HEAD).await?;
        let append = client.prepare_cached(APPEND_PLANE).await?;
        let seqs = lock_and_count(client, &lock, events.events.len()).await?;
        let (kinds, bodies): (Vec<&str>, Vec<&[u8]>) = events
            .events
            .iter()
            .map(|(kind, body)| (kind.as_str(), body.as_slice()))
            .unzip();
        let project = events.project_id.as_ref().map(|project| project.0.as_str());
        client
            .execute(
                &append,
                &[
                    &seqs,
                    &kinds,
                    &bodies,
                    &events.job_id,
                    &project,
                    &issue,
                    &attempt,
                    &lease_epoch,
                    &seqs.last(),
                ],
            )
            .await?;
        Ok(())
    }

    /// Runs [`PgJobLog::append_plane_in`] of `events` on one connection, between the statements
    /// `begin` and `end`, for the tests outside the crate, which have no locked transaction. Each
    /// answer is waited for no longer than the log's lock wait and the queue's answer margin.
    #[cfg(feature = "pg-tests")]
    #[doc(hidden)]
    pub async fn append_plane_between(
        &self,
        events: &JobEvents,
        begin: &str,
        end: &str,
    ) -> Result<(), PgJobLogError> {
        let object = self.pool.get().await.map_err(PgJobLogError::Pool)?;
        let client = LimitedClient::new(object, self.bounds.statement_limit());
        client.batch_execute(begin).await?;
        let result = Self::append_plane_in(&client, events).await;
        client.batch_execute(end).await?;
        result
    }

    /// Appends `event` as [`PgJobLog::append_in`] does, in a READ COMMITTED transaction of its
    /// own that waits at most the log's lock wait for the head lock, and commits it. Each answer
    /// is waited for no longer than that lock wait and the queue's answer margin. A commit that
    /// got no answer is [`PgJobLogError::Unanswered`] for which
    /// [`PgJobLogError::may_have_committed`] is true: the event may be stored.
    pub async fn append(&self, event: NewEvent) -> Result<Appended, PgJobLogError> {
        let object = self.pool.get().await.map_err(PgJobLogError::Pool)?;
        let tx = LimitedTx::begin(object, &self.bounds.tx_limits(false)).await?;
        let appended = Self::append_in(&tx, event).await.map(Ending::Commit);
        tx.end(appended).await
    }

    /// Records that the runner's event at `runner_seq` was handled without a row: fenced or
    /// ignored. The same contract as [`PgJobLog::append_in`]: READ COMMITTED only, checked;
    /// `runner_seq` above `i64::MAX` refused; the head lock taken last, after the queue's
    /// advisory lock, any row locks and `facts_head` when the transaction appends facts, with no
    /// lock after it; commit left to the caller. Under the head lock it
    /// only moves the watermark to `runner_seq` if that is the next seq.
    #[cfg_attr(
        not(all(test, feature = "pg-tests")),
        expect(
            dead_code,
            reason = "only the tests call it until serve-mode ingest does"
        )
    )]
    pub(crate) async fn mark_handled_in(
        tx: &LimitedTx,
        runner_id: &RunnerId,
        outbox_epoch: &str,
        runner_seq: u64,
    ) -> Result<(), PgJobLogError> {
        let position = Position::new(runner_id, outbox_epoch, runner_seq)?;
        check_isolation(tx).await?;
        lock_head(tx).await?;
        watermark(tx, &position).await
    }

    /// The committed watermark of `runner_id` in `outbox_epoch`: the highest `runner_seq` below
    /// which every seq is committed, or `None` when nothing is acknowledged yet (0).
    pub async fn acked_seq(
        &self,
        runner_id: &RunnerId,
        outbox_epoch: &str,
    ) -> Result<Option<u64>, PgJobLogError> {
        let client = self.client(self.bounds.statement_limit()).await?;
        let row = client
            .query_opt(ACKED, &[&runner_id.0, &outbox_epoch])
            .await?;
        Ok(row.and_then(|row| u64::try_from(row.get::<_, i64>(0)).ok()))
    }

    /// Every committed event of job `job_id` of kind `kind`, in `item_seq` order.
    pub async fn events(&self, job_id: i64, kind: &str) -> Result<Vec<LoggedEvent>, PgJobLogError> {
        let client = self.client(self.bounds.statement_limit()).await?;
        let rows = client.query(EVENTS, &[&job_id, &kind]).await?;
        rows.iter()
            .map(|row| {
                let issue = row
                    .try_get::<_, Option<i64>>("issue")?
                    .and_then(|issue| u64::try_from(issue).ok())
                    .map(IssueNumber);
                Ok(LoggedEvent {
                    item_seq: row.try_get("item_seq")?,
                    job_id: row.try_get("job_id")?,
                    project_id: row
                        .try_get::<_, Option<String>>("project_id")?
                        .map(ProjectId),
                    issue,
                    at: row.try_get("at")?,
                    recorded_at: row.try_get("recorded_at")?,
                    kind: row.try_get("kind")?,
                    body: row
                        .try_get::<_, Option<Vec<u8>>>("body")?
                        .unwrap_or_default(),
                })
            })
            .collect::<Result<_, tokio_postgres::Error>>()
            .map_err(PgJobLogError::Query)
    }

    /// Folds each (job, attempt) whose newest event was recorded more than `retention` before
    /// `now` into its `job_log_summaries` row, new or merged, and deletes those events, in one
    /// statement: nothing is deleted without being counted. An event committed after the
    /// statement's snapshot is left for a later run, which merges it into the same row. The
    /// statement's answer is waited for no longer than the longer limit; with no answer it may
    /// have committed.
    pub async fn prune(
        &self,
        now: SystemTime,
        retention: Duration,
    ) -> Result<Pruned, PgJobLogError> {
        let cut = now
            .checked_sub(retention)
            .ok_or(PgJobLogError::OutOfRange("a cut before the epoch"))?;
        let client = self.client(self.bounds.long_limit()).await?;
        let row = client.autocommit(client.query_one(PRUNE, &[&cut])).await?;
        let count = |index: usize| u64::try_from(row.get::<_, i64>(index)).unwrap_or_default();
        Ok(Pruned {
            deleted: count(0),
            summaries: count(1),
        })
    }

    /// A pooled connection that waits for each answer no longer than `limit`.
    async fn client(&self, limit: AnswerLimit) -> Result<LimitedClient, PgJobLogError> {
        let object = self.pool.get().await.map_err(PgJobLogError::Pool)?;
        Ok(LimitedClient::new(object, limit))
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::{
        ACKED, ADVANCE_HEAD, APPEND_INTERACTIONS, APPEND_PLANE, EVENTS, INSERT, ISOLATION,
        LOCK_HEAD, NOTIFY, Notification, PRUNE, PgJobLogError, STORED, WATERMARK, to_bigint,
    };

    const ALL: &[&str] = &[
        ISOLATION,
        LOCK_HEAD,
        INSERT,
        STORED,
        ADVANCE_HEAD,
        NOTIFY,
        APPEND_INTERACTIONS,
        APPEND_PLANE,
        WATERMARK,
        ACKED,
        PRUNE,
        EVENTS,
    ];

    #[test]
    fn a_notification_round_trips() {
        let sent = Notification {
            job_id: Some(42),
            item_seq: Uuid::now_v7(),
        };
        let payload = sent.to_string();
        assert_eq!(payload, format!("42:{}", sent.item_seq));
        assert_eq!(Notification::parse(&payload).unwrap(), sent);
    }

    #[test]
    fn a_runner_level_notification_has_an_empty_job_id() {
        let sent = Notification {
            job_id: None,
            item_seq: Uuid::now_v7(),
        };
        let payload = sent.to_string();
        assert_eq!(payload, format!(":{}", sent.item_seq));
        assert_eq!(Notification::parse(&payload).unwrap(), sent);
    }

    #[test]
    fn a_malformed_notification_is_refused() {
        let seq = Uuid::now_v7();
        for payload in [
            String::new(),
            "42".to_owned(),
            format!("x:{seq}"),
            "42:not-a-uuid".to_owned(),
            format!("42:{}", seq.simple()),
        ] {
            assert!(
                matches!(
                    Notification::parse(&payload),
                    Err(PgJobLogError::Payload(_))
                ),
                "{payload}"
            );
        }
    }

    #[test]
    fn an_unsigned_value_converts_up_to_i64_max() {
        assert_eq!(to_bigint(i64::MAX as u64, "runner_seq").unwrap(), i64::MAX);
        assert!(matches!(
            to_bigint(i64::MAX as u64 + 1, "runner_seq"),
            Err(PgJobLogError::OutOfRange("runner_seq"))
        ));
    }

    #[test]
    fn every_table_is_named_in_full() {
        for text in ALL {
            for keyword in ["FROM ", "INTO ", "UPDATE ", "JOIN ", "USING "] {
                for (at, _) in text.match_indices(keyword) {
                    let rest = &text[at + keyword.len()..];
                    assert!(!rest.starts_with("job_log"), "{keyword}in {text}");
                }
            }
            if text.contains("job_log") && text != &NOTIFY {
                assert!(text.contains("mintswarm.job_log"), "{text}");
            }
        }
    }

    #[test]
    fn the_store_reads_no_now() {
        for text in ALL {
            assert!(!text.contains("now()"), "{text}");
        }
    }
}
