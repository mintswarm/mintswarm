//! [`PgWatchLog`], the [`WatchLog`] in Postgres, in `mintswarm.watch_log` and its one-row
//! `mintswarm.watch_log_meta`.
//!
//! - **Append:** one READ COMMITTED transaction takes `pg_advisory_xact_lock` on
//!   [`WATCH_LOG_LOCK_KEY`] in a statement of its own, then reads the latest id, stored or
//!   pruned, calls [`next_id`] and inserts. Postgres makes a commit visible before it releases
//!   the transaction's locks, so the next appender, in this instance or another, reads a
//!   committed latest id, and ids rise in commit order. A caller that already holds a READ
//!   COMMITTED transaction may append in it through `append_locked`, which sends the lock, the
//!   read and the insert alone; it takes the watch log's lock last, after any lock it holds,
//!   and keeps it to its own commit.
//! - **Lock bounds:** each locking transaction sets a local `lock_timeout`, so a waiter fails
//!   with [`PgWatchLogError::Lock`] rather than queueing without limit, and a local
//!   `idle_in_transaction_session_timeout`, so the server ends the session of a holder that
//!   stalls between statements.
//! - **Read:** one REPEATABLE READ READ ONLY transaction reads the epoch, `pruned_through`, the
//!   oldest `at` and the rows together. SQL narrows on kind and repository, and only
//!   over-includes; [`Filter::matches`] decides.
//! - **Prune:** the cut is found in a read-only snapshot without the lock. Appends commit in id
//!   order under the lock, so any snapshot sees an id prefix of the log, and an older cut is
//!   still a valid prefix. The rows up to the cut are deleted in chunks, each one short locked
//!   transaction that also raises `pruned_through`, so a large prune never holds the lock long.
//!   A prune is not atomic: on an error, the chunks already committed stay removed.
//! - **Answer limit:** every call waits for each answer of the database no longer than its lock
//!   wait and [`ANSWER_MARGIN`](crate::queue::ANSWER_MARGIN), 30 s at the defaults, whatever the
//!   server does: the epoch read of [`PgWatchLog::new`], every statement of its transactions, the
//!   prune's included, their commits, and the single reads behind `head` and `oldest`. A missing
//!   answer is [`PgWatchLogError::Unanswered`], and the connection is closed. A commit that got
//!   no answer may have happened ([`PgWatchLogError::may_have_committed`]).
//!
//! A transaction owns its pooled connection and sends `BEGIN`, `COMMIT` and `ROLLBACK`
//! itself. An error that leaves the session healthy rolls back and returns the connection to the
//! pool; a transport error, a missing answer, a failed `ROLLBACK` or a future dropped while the
//! transaction is open takes the connection out of the pool and closes it, so the server rolls
//! back and releases the lock.
//!
//! [`WatchLog::failure`] classes a lock wait that ran out, a pool wait that timed out, a lost
//! connection and the SQLSTATEs of class `08`, `57P01`, `57P02`, `57P03`, `53300`, `40001` and
//! `40P01` as [`StoreFailure::Retry`], a missing answer, to a statement or to a commit, as
//! [`StoreFailure::Unanswered`], a changed epoch as [`StoreFailure::Recreated`], and anything
//! else as [`StoreFailure::Permanent`].
//!
//! Every statement names its tables in full, since pool connections do not set `search_path`.

use std::error::Error as _;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use deadpool_postgres::{Pool, PoolError};
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::watch::v1::WatchEvent;
use mintswarm_proto::watch::v1::watch_event::Body;
use prost::Message;
use tokio_postgres::Row;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::{FromSql, ToSql};
use uuid::Uuid;

use super::store::{AppendOutcome, Gap, Page, Pruned, StoreFailure, WatchLog};
use super::{Cursor, Filter, Retention, WatchError, next_id};
use crate::limited::{AnswerLimit, sql};
use crate::queue::{LimitedClient, LockBounds, StatementError, Unanswered};

/// The transaction-level advisory lock appends and prune chunks take: `b"mswmwatc"`, distinct
/// from the migration and leader locks.
pub const WATCH_LOG_LOCK_KEY: i64 = 0x6d73_776d_7761_7463;

/// How long a locking transaction waits for [`WATCH_LOG_LOCK_KEY`] before it fails with
/// [`PgWatchLogError::Lock`].
pub const LOCK_WAIT_DEFAULT: Duration = Duration::from_secs(10);

/// How long a transaction may sit idle between statements before the server ends its session.
pub const LOCK_IDLE_DEFAULT: Duration = Duration::from_secs(5);

/// How many rows one prune chunk deletes at most.
pub const PRUNE_CHUNK_DEFAULT: u32 = 5000;

/// The rows one read batch fetches: the `LIMIT` of [`READ_SQL`] and [`READ_PAYLOAD_SQL`], bound
/// as `$5`, a `bigint`, and the length below which a batch is the last.
const READ_BATCH: u16 = 256;

/// Seconds from Postgres's earliest `timestamptz`, 4714-11-24 00:00:00 UTC BC, to the Unix
/// epoch.
const PG_TIMESTAMPTZ_MIN_BEFORE_UNIX: u64 = 210_866_803_200;

const EPOCH_SQL: &str = "SELECT epoch FROM mintswarm.watch_log_meta";

const LOCK_SQL: &str = "SELECT pg_advisory_xact_lock($1)";

const LATEST_SQL: &str = "SELECT greatest(\
     (SELECT id FROM mintswarm.watch_log ORDER BY id DESC LIMIT 1), \
     (SELECT pruned_through FROM mintswarm.watch_log_meta))";

const INSERT_SQL: &str = "INSERT INTO mintswarm.watch_log \
     (id, at, kind, repository, item_number, actor_login, delivery, envelope, payload) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
     ON CONFLICT (delivery) DO NOTHING RETURNING id";

const META_SQL: &str = "SELECT epoch, pruned_through FROM mintswarm.watch_log_meta";

const OLDEST_AT_SQL: &str = "SELECT (SELECT at FROM mintswarm.watch_log ORDER BY id LIMIT 1)";

const READ_SQL: &str = "SELECT id, envelope FROM mintswarm.watch_log \
     WHERE id > $1 AND (kind = ANY($2) OR kind LIKE ANY($3)) \
     AND (cardinality($4::text[]) = 0 OR repository = ANY($4)) \
     ORDER BY id LIMIT $5";

const READ_PAYLOAD_SQL: &str = "SELECT id, envelope, payload FROM mintswarm.watch_log \
     WHERE id > $1 AND (kind = ANY($2) OR kind LIKE ANY($3)) \
     AND (cardinality($4::text[]) = 0 OR repository = ANY($4)) \
     ORDER BY id LIMIT $5";

const HEAD_SQL: &str = "SELECT m.epoch, \
     (SELECT id FROM mintswarm.watch_log ORDER BY id DESC LIMIT 1) \
     FROM mintswarm.watch_log_meta m";

const OLDEST_SQL: &str = "SELECT m.epoch, \
     (SELECT id FROM mintswarm.watch_log ORDER BY id LIMIT 1) \
     FROM mintswarm.watch_log_meta m";

const PRUNED_THROUGH_SQL: &str = "SELECT pruned_through FROM mintswarm.watch_log_meta";

const COUNT_CUT_SQL: &str = "SELECT id FROM mintswarm.watch_log ORDER BY id DESC OFFSET $1 LIMIT 1";

/// The materialised CTE keeps the planner off a backward primary-key scan over the retained
/// window.
const AGE_CUT_SQL: &str = "WITH expired AS MATERIALIZED \
     (SELECT id FROM mintswarm.watch_log WHERE at < $1) \
     SELECT id FROM expired ORDER BY id DESC LIMIT 1";

const CHUNK_SQL: &str = "WITH d AS (DELETE FROM mintswarm.watch_log WHERE id IN \
     (SELECT id FROM mintswarm.watch_log WHERE id > $1 AND id <= $2 ORDER BY id LIMIT $3) \
     RETURNING id), \
     top AS (SELECT id FROM d ORDER BY id DESC LIMIT 1) \
     UPDATE mintswarm.watch_log_meta \
     SET pruned_through = greatest(pruned_through, (SELECT id FROM top)) \
     RETURNING pruned_through, (SELECT count(*) FROM d), (SELECT id FROM top)";

/// Why a [`PgWatchLog`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum PgWatchLogError {
    /// The database refused a statement, or the connection failed.
    #[error("the watch log's database failed")]
    Postgres(#[source] tokio_postgres::Error),
    /// No connection could be taken from the pool.
    #[error("no connection to the watch log's database")]
    Pool(#[source] PoolError),
    /// A stored envelope does not decode as a `WatchEvent`.
    #[error("a stored watch event does not decode")]
    Envelope(#[source] prost::DecodeError),
    /// A watch rule refused a value.
    #[error(transparent)]
    Watch(#[from] WatchError),
    /// The lock wait ran out (SQLSTATE `55P03`); the call can be retried.
    #[error("the watch log's lock was not granted in time")]
    Lock(#[source] tokio_postgres::Error),
    /// The database did not answer a statement or a commit within the answer limit, and the
    /// connection is closed. An unanswered commit may have happened.
    #[error(transparent)]
    Unanswered(Unanswered),
    /// The stored epoch is not the one read at construction: the store was recreated under a
    /// running instance.
    #[error("the watch log store was recreated: epoch {cached} is now {stored}")]
    StoreRecreated {
        /// The epoch read at construction.
        cached: Uuid,
        /// The epoch stored now.
        stored: Uuid,
    },
}

impl PgWatchLogError {
    /// Whether the call may succeed when retried as it is: true for [`Self::Lock`] only.
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Lock(_))
    }

    /// Whether what the call sent may have been committed all the same: true for a commit that
    /// got no answer.
    pub fn may_have_committed(&self) -> bool {
        matches!(self, Self::Unanswered(missing) if missing.may_have_committed())
    }

    /// Whether the session is still healthy after this error, so a `ROLLBACK` can return the
    /// connection to the pool.
    pub(crate) fn keeps_session(&self) -> bool {
        match self {
            Self::Postgres(error) | Self::Lock(error) => error.code().is_some(),
            Self::Pool(_) | Self::Unanswered(_) => false,
            Self::Envelope(_) | Self::Watch(_) | Self::StoreRecreated { .. } => true,
        }
    }
}

/// What [`class`] reads of a database or pool error.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Reading {
    /// The connection is closed.
    Closed,
    /// The connection failed with an I/O error.
    Io,
    /// The server answered with this SQLSTATE.
    Code(SqlState),
    /// No pooled connection came in time.
    PoolTimeout,
    /// The pool failed in another way.
    PoolOther,
    /// Anything else.
    Other,
}

/// What `error` is, for [`class`].
fn reading(error: &tokio_postgres::Error) -> Reading {
    if error.is_closed() {
        Reading::Closed
    } else if let Some(code) = error.code() {
        Reading::Code(code.clone())
    } else if error
        .source()
        .is_some_and(|source| source.downcast_ref::<std::io::Error>().is_some())
    {
        Reading::Io
    } else {
        Reading::Other
    }
}

/// The class of a read error: retried for a lost connection, a pool timeout, a connection
/// exception (class `08`), a server shutting down, crashed or still starting, too many
/// connections, a serialisation failure or a deadlock.
fn class(reading: &Reading) -> StoreFailure {
    let retried = [
        SqlState::ADMIN_SHUTDOWN,
        SqlState::CRASH_SHUTDOWN,
        SqlState::CANNOT_CONNECT_NOW,
        SqlState::TOO_MANY_CONNECTIONS,
        SqlState::T_R_SERIALIZATION_FAILURE,
        SqlState::T_R_DEADLOCK_DETECTED,
    ];
    match reading {
        Reading::Closed | Reading::Io | Reading::PoolTimeout => StoreFailure::Retry,
        Reading::Code(code) if code.code().starts_with("08") || retried.contains(code) => {
            StoreFailure::Retry
        }
        Reading::Code(_) | Reading::PoolOther | Reading::Other => StoreFailure::Permanent,
    }
}

/// A statement's error, or a Postgres error, as a [`PgWatchLogError`]: [`PgWatchLogError::Lock`]
/// for a lock wait that ran out.
fn pg(error: impl Into<StatementError>) -> PgWatchLogError {
    match error.into() {
        StatementError::Postgres(error) if error.code() == Some(&SqlState::LOCK_NOT_AVAILABLE) => {
            PgWatchLogError::Lock(error)
        }
        StatementError::Postgres(error) => PgWatchLogError::Postgres(error),
        StatementError::Unanswered(error) => PgWatchLogError::Unanswered(error),
    }
}

/// Column `index` of `row`.
pub(super) fn get<'a, T: FromSql<'a>>(row: &'a Row, index: usize) -> Result<T, PgWatchLogError> {
    row.try_get(index).map_err(pg)
}

/// A [`WatchLog`] in Postgres, taking a connection from its pool for each call. Any number of
/// instances can share one store: appends and prune chunks are serialised by
/// [`WATCH_LOG_LOCK_KEY`] in the database.
#[derive(Clone)]
pub struct PgWatchLog {
    pub(super) pool: Pool,
    epoch: Uuid,
    bounds: LockBounds,
    prune_chunk: u32,
}

impl std::fmt::Debug for PgWatchLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgWatchLog")
            .field("pool", &self.pool.status())
            .field("epoch", &self.epoch)
            .field("bounds", &self.bounds)
            .field("prune_chunk", &self.prune_chunk)
            .finish()
    }
}

impl PgWatchLog {
    /// A store on `pool`, whose database holds the watch log tables, with the default lock
    /// timeouts and prune chunk. Reads the store epoch once, waiting for its answer no longer
    /// than the answer limit of [`LOCK_WAIT_DEFAULT`].
    pub async fn new(pool: Pool) -> Result<Self, PgWatchLogError> {
        Self::open(pool, Self::default_bounds()).await
    }

    /// The watch log's own lock wait and idle limit, with the answer limit that follows.
    pub(crate) fn default_bounds() -> LockBounds {
        LockBounds::new(LOCK_WAIT_DEFAULT, LOCK_IDLE_DEFAULT)
    }

    /// A store on `pool` under `bounds`, with the default prune chunk. Reads the store epoch
    /// once, under the statement limit of `bounds`.
    pub(crate) async fn open(pool: Pool, bounds: LockBounds) -> Result<Self, PgWatchLogError> {
        let epoch = {
            let object = pool.get().await.map_err(PgWatchLogError::Pool)?;
            let client = LimitedClient::new(object, bounds.statement_limit());
            let statement = client.prepare_cached(EPOCH_SQL).await.map_err(pg)?;
            let row = client.query_one(&statement, &[]).await.map_err(pg)?;
            get(&row, 0)?
        };
        Ok(Self::at_epoch(pool, epoch, bounds))
    }

    /// A store on `pool` with the epoch `epoch`, under `bounds`, without reading the database.
    fn at_epoch(pool: Pool, epoch: Uuid, bounds: LockBounds) -> Self {
        Self {
            pool,
            epoch,
            bounds,
            prune_chunk: PRUNE_CHUNK_DEFAULT,
        }
    }

    /// The store with a lock wait of `lock_wait` and an idle limit of `idle`, each rounded up to
    /// whole milliseconds, at least 1 and at most `i32::MAX`, and the answer limit that follows.
    #[must_use]
    pub fn with_lock_timeouts(self, lock_wait: Duration, idle: Duration) -> Self {
        Self {
            bounds: self.bounds.with_limits(lock_wait, idle),
            ..self
        }
    }

    /// The limit each call waits for one answer.
    pub(super) fn limit(&self) -> AnswerLimit {
        self.bounds.statement_limit()
    }

    /// The store with prune chunks of at most `rows` rows, at least 1.
    #[must_use]
    pub fn with_prune_chunk(self, rows: u32) -> Self {
        Self {
            prune_chunk: rows.max(1),
            ..self
        }
    }

    pub(super) fn lock_prologue(&self) -> String {
        format!(
            "BEGIN ISOLATION LEVEL READ COMMITTED; SET LOCAL lock_timeout = {}; \
             SET LOCAL idle_in_transaction_session_timeout = {}",
            self.bounds.lock_wait(),
            self.bounds.idle()
        )
    }

    fn snapshot_prologue(&self) -> String {
        format!(
            "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY; \
             SET LOCAL idle_in_transaction_session_timeout = {}",
            self.bounds.idle()
        )
    }

    /// Begins a locking transaction: the lock prologue, then the lock in a statement of its own,
    /// so the next statement takes its snapshot after the lock is granted.
    async fn lock(&self, tx: &Tx) -> Result<(), PgWatchLogError> {
        tx.batch(&self.lock_prologue()).await?;
        tx.execute(LOCK_SQL, &[&WATCH_LOG_LOCK_KEY]).await
    }

    fn check_epoch(&self, stored: Uuid) -> Result<(), PgWatchLogError> {
        if stored == self.epoch {
            Ok(())
        } else {
            Err(PgWatchLogError::StoreRecreated {
                cached: self.epoch,
                stored,
            })
        }
    }

    /// Appends in a locking transaction of its own: the lock prologue, then [`append_locked`].
    async fn append_in(
        &self,
        tx: &Tx,
        event: WatchEvent,
        payload: Vec<u8>,
        delivery: Option<String>,
        at: SystemTime,
    ) -> Result<AppendOutcome, PgWatchLogError> {
        tx.batch(&self.lock_prologue()).await?;
        append_locked(tx.client(), event, payload, delivery, at).await
    }

    async fn read_in(
        &self,
        tx: &Tx,
        after: Option<Cursor>,
        filter: &Filter,
        limit: usize,
        include_payload: bool,
    ) -> Result<Page, PgWatchLogError> {
        tx.batch(&self.snapshot_prologue()).await?;
        let meta = tx.query_one(META_SQL, &[]).await?;
        self.check_epoch(get(&meta, 0)?)?;
        let pruned_through: Option<Uuid> = get(&meta, 1)?;
        // Every row at or below `pruned_through` is gone, and nil sorts below every id.
        let from_oldest = pruned_through.unwrap_or_else(Uuid::nil);
        let (mut last, gap) = match after {
            None => (from_oldest, None),
            Some(cursor) if cursor.epoch() != self.epoch => (from_oldest, Some(Gap::StoreChanged)),
            Some(cursor) if pruned_through.is_some_and(|p| cursor.id() < p) => {
                let row = tx.query_one(OLDEST_AT_SQL, &[]).await?;
                let pruned_before = get(&row, 0)?;
                (from_oldest, Some(Gap::Expired { pruned_before }))
            }
            Some(cursor) => (cursor.id(), None),
        };
        let mut events = Vec::new();
        if limit == 0 {
            return Ok(Page { events, gap });
        }
        let (exact, prefixes) = kind_narrowing(filter);
        let repositories: Vec<String> = filter
            .as_proto()
            .repositories
            .iter()
            .map(|repository| repository.to_ascii_lowercase())
            .collect();
        let sql = if include_payload {
            READ_PAYLOAD_SQL
        } else {
            READ_SQL
        };
        let batch = i64::from(READ_BATCH);
        loop {
            let rows = tx
                .query(sql, &[&last, &exact, &prefixes, &repositories, &batch])
                .await?;
            for row in &rows {
                last = get(row, 0)?;
                let envelope: &[u8] = get(row, 1)?;
                let mut event = WatchEvent::decode(envelope).map_err(PgWatchLogError::Envelope)?;
                if !filter.matches(&event) {
                    continue;
                }
                event.id = last.to_string();
                event.cursor = Cursor::new(self.epoch, last)?.to_string();
                if include_payload && let Some(Body::GithubWebhook(webhook)) = &mut event.body {
                    webhook.payload = get(row, 2)?;
                }
                events.push(event);
                if events.len() == limit {
                    return Ok(Page { events, gap });
                }
            }
            if rows.len() < usize::from(READ_BATCH) {
                return Ok(Page { events, gap });
            }
        }
    }

    /// The cursor of the newest or oldest stored event.
    async fn end_cursor(&self, sql: &str) -> Result<Option<Cursor>, PgWatchLogError> {
        let object = self.pool.get().await.map_err(PgWatchLogError::Pool)?;
        let client = LimitedClient::new(object, self.limit());
        let statement = client.prepare_cached(sql).await.map_err(pg)?;
        let row = client.query_one(&statement, &[]).await.map_err(pg)?;
        self.check_epoch(get(&row, 0)?)?;
        let id: Option<Uuid> = get(&row, 1)?;
        Ok(id.map(|id| Cursor::new(self.epoch, id)).transpose()?)
    }

    /// The cut of a prune, found in a read-only snapshot without the lock: the stored
    /// `pruned_through` and the newest id to remove, if any.
    async fn cut_in(
        &self,
        tx: &Tx,
        retention: &Retention,
        now: SystemTime,
    ) -> Result<(Option<Uuid>, Option<Uuid>), PgWatchLogError> {
        tx.batch(&self.snapshot_prologue()).await?;
        let row = tx.query_one(PRUNED_THROUGH_SQL, &[]).await?;
        let pruned_through: Option<Uuid> = get(&row, 0)?;
        let offset = i64::try_from(retention.max_events()).unwrap_or(i64::MAX);
        let by_count: Option<Uuid> = match tx.query_opt(COUNT_CUT_SQL, &[&offset]).await? {
            Some(row) => get(&row, 0)?,
            None => None,
        };
        let earliest = UNIX_EPOCH.checked_sub(Duration::from_secs(PG_TIMESTAMPTZ_MIN_BEFORE_UNIX));
        let age_limit = now
            .checked_sub(retention.max_age())
            .filter(|limit| earliest.is_some_and(|earliest| *limit >= earliest));
        let by_age: Option<Uuid> = match age_limit {
            Some(limit) => match tx.query_opt(AGE_CUT_SQL, &[&limit]).await? {
                Some(row) => get(&row, 0)?,
                None => None,
            },
            None => None,
        };
        Ok((pruned_through, by_count.max(by_age)))
    }

    /// One prune chunk under the lock: removes up to `prune_chunk` ids above `lower` and at most
    /// `cut`, and gives the new `pruned_through`, the count removed and the last id removed.
    async fn chunk_in(
        &self,
        tx: &Tx,
        lower: Uuid,
        cut: Uuid,
    ) -> Result<(Option<Uuid>, u64, Option<Uuid>), PgWatchLogError> {
        self.lock(tx).await?;
        let chunk = i64::from(self.prune_chunk);
        let row = tx.query_one(CHUNK_SQL, &[&lower, &cut, &chunk]).await?;
        let pruned_through: Option<Uuid> = get(&row, 0)?;
        let count: i64 = get(&row, 1)?;
        let top: Option<Uuid> = get(&row, 2)?;
        Ok((pruned_through, u64::try_from(count).unwrap_or(0), top))
    }
}

/// Appends `event` in the READ COMMITTED transaction open on `client`: takes
/// [`WATCH_LOG_LOCK_KEY`] in a statement of its own, reads the latest id, stored or pruned, and
/// inserts. It sends no `BEGIN` and no `SET LOCAL`, so the lock wait is the transaction's own,
/// and the lock is held to the caller's commit or rollback.
pub(crate) async fn append_locked(
    client: &LimitedClient,
    mut event: WatchEvent,
    payload: Vec<u8>,
    delivery: Option<String>,
    at: SystemTime,
) -> Result<AppendOutcome, PgWatchLogError> {
    let lock = client.prepare_cached(LOCK_SQL).await.map_err(pg)?;
    client
        .execute(&lock, &[&WATCH_LOG_LOCK_KEY])
        .await
        .map_err(pg)?;
    let latest = client.prepare_cached(LATEST_SQL).await.map_err(pg)?;
    let row = client.query_one(&latest, &[]).await.map_err(pg)?;
    let id = next_id(get(&row, 0)?)?;
    // The envelope keeps `at` but not `id` or `cursor`: the key and the epoch give them.
    event.id.clear();
    event.at = Some(Timestamp::from(at));
    event.cursor.clear();
    if let Some(Body::GithubWebhook(webhook)) = &mut event.body {
        webhook.payload.clear();
    }
    let envelope = event.encode_to_vec();
    let repository = event
        .subject
        .as_ref()
        .map(|subject| subject.repository.to_ascii_lowercase());
    let item_number = event
        .subject
        .as_ref()
        .filter(|subject| subject.number != 0)
        .and_then(|subject| i64::try_from(subject.number).ok());
    let actor_login = event.actor.as_ref().map(|actor| actor.login.clone());
    let insert = client.prepare_cached(INSERT_SQL).await.map_err(pg)?;
    let rows = client
        .query(
            &insert,
            &[
                &id,
                &at,
                &event.kind,
                &repository,
                &item_number,
                &actor_login,
                &delivery,
                &envelope,
                &payload,
            ],
        )
        .await
        .map_err(pg)?;
    Ok(if rows.is_empty() {
        AppendOutcome::Duplicate
    } else {
        AppendOutcome::Appended(id)
    })
}

/// The exact kinds and the escaped `LIKE` patterns of `filter`'s `<domain>.*` prefixes.
fn kind_narrowing(filter: &Filter) -> (Vec<String>, Vec<String>) {
    let mut exact = Vec::new();
    let mut prefixes = Vec::new();
    for kind in &filter.as_proto().kinds {
        match kind.strip_suffix('*') {
            Some(prefix) => prefixes.push(format!("{}%", escape_like(prefix))),
            None => exact.push(kind.clone()),
        }
    }
    (exact, prefixes)
}

/// `text` with the `LIKE` metacharacters `\`, `%` and `_` escaped by the default `\`.
fn escape_like(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

impl WatchLog for PgWatchLog {
    type Error = PgWatchLogError;

    fn failure(error: &PgWatchLogError) -> StoreFailure {
        match error {
            error if error.is_retryable() => StoreFailure::Retry,
            PgWatchLogError::Unanswered(_) => StoreFailure::Unanswered,
            PgWatchLogError::StoreRecreated { .. } => StoreFailure::Recreated,
            PgWatchLogError::Postgres(error) | PgWatchLogError::Pool(PoolError::Backend(error)) => {
                class(&reading(error))
            }
            PgWatchLogError::Pool(PoolError::Timeout(_)) => class(&Reading::PoolTimeout),
            PgWatchLogError::Pool(_) => class(&Reading::PoolOther),
            _ => StoreFailure::Permanent,
        }
    }

    async fn append(
        &self,
        event: WatchEvent,
        payload: Vec<u8>,
        delivery: Option<String>,
        at: SystemTime,
    ) -> Result<AppendOutcome, PgWatchLogError> {
        let tx = Tx::new(&self.pool, self.limit()).await?;
        let result = self.append_in(&tx, event, payload, delivery, at).await;
        tx.finish(result).await
    }

    fn epoch(&self) -> Uuid {
        self.epoch
    }

    async fn read_after(
        &self,
        after: Option<Cursor>,
        filter: &Filter,
        limit: usize,
        include_payload: bool,
    ) -> Result<Page, PgWatchLogError> {
        let tx = Tx::new(&self.pool, self.limit()).await?;
        let result = self
            .read_in(&tx, after, filter, limit, include_payload)
            .await;
        tx.finish(result).await
    }

    async fn head(&self) -> Result<Option<Cursor>, PgWatchLogError> {
        self.end_cursor(HEAD_SQL).await
    }

    async fn oldest(&self) -> Result<Option<Cursor>, PgWatchLogError> {
        self.end_cursor(OLDEST_SQL).await
    }

    async fn prune(
        &self,
        retention: &Retention,
        now: SystemTime,
    ) -> Result<Pruned, PgWatchLogError> {
        let tx = Tx::new(&self.pool, self.limit()).await?;
        let result = self.cut_in(&tx, retention, now).await;
        let (mut pruned_through, cut) = tx.finish(result).await?;
        let mut removed = 0;
        let Some(cut) = cut else {
            return Ok(Pruned {
                removed,
                pruned_through,
            });
        };
        // Every row at or below the lower bound is gone, so each scan starts above the dead
        // index entries earlier chunks and prunes left.
        let mut lower = pruned_through.unwrap_or_else(Uuid::nil);
        loop {
            let tx = Tx::new(&self.pool, self.limit()).await?;
            let result = self.chunk_in(&tx, lower, cut).await;
            let (through, count, top) = tx.finish(result).await?;
            removed += count;
            pruned_through = through;
            if let Some(top) = top {
                lower = top;
            }
            if count < u64::from(self.prune_chunk) {
                return Ok(Pruned {
                    removed,
                    pruned_through,
                });
            }
        }
    }
}

/// A transaction of a [`PgWatchLog`], owning its pooled connection, which waits for each answer
/// no longer than its answer limit.
pub(super) struct Tx {
    client: LimitedClient,
    /// Set from before `BEGIN` is sent until `COMMIT` or `ROLLBACK` succeeds.
    open: bool,
}

impl Drop for Tx {
    fn drop(&mut self) {
        if self.open {
            self.client.close();
        }
    }
}

impl Tx {
    /// A connection from `pool`, waiting at most `limit` for each answer, counted as open before
    /// anything is sent on it.
    pub(super) async fn new(pool: &Pool, limit: AnswerLimit) -> Result<Self, PgWatchLogError> {
        let object = pool.get().await.map_err(PgWatchLogError::Pool)?;
        Ok(Self {
            client: LimitedClient::new(object, limit),
            open: true,
        })
    }

    pub(super) fn client(&self) -> &LimitedClient {
        &self.client
    }

    pub(super) async fn batch(&self, sql: &str) -> Result<(), PgWatchLogError> {
        self.client.batch_execute(sql).await.map_err(pg)
    }

    pub(super) async fn execute(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<(), PgWatchLogError> {
        let statement = self.client.prepare_cached(sql).await.map_err(pg)?;
        self.client.execute(&statement, params).await.map_err(pg)?;
        Ok(())
    }

    pub(super) async fn query(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, PgWatchLogError> {
        let statement = self.client.prepare_cached(sql).await.map_err(pg)?;
        self.client.query(&statement, params).await.map_err(pg)
    }

    pub(super) async fn query_one(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Row, PgWatchLogError> {
        let statement = self.client.prepare_cached(sql).await.map_err(pg)?;
        self.client.query_one(&statement, params).await.map_err(pg)
    }

    async fn query_opt(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Option<Row>, PgWatchLogError> {
        let statement = self.client.prepare_cached(sql).await.map_err(pg)?;
        self.client.query_opt(&statement, params).await.map_err(pg)
    }

    /// Ends the transaction after `result`: `COMMIT` on success, `ROLLBACK` on an error that
    /// leaves the session healthy. Any other error, or a failed `COMMIT` or `ROLLBACK`, leaves
    /// it open, so the drop takes the connection out of the pool. A `COMMIT` that got no answer
    /// is [`Unanswered::Commit`], since it may have happened.
    pub(super) async fn finish<T>(
        mut self,
        result: Result<T, PgWatchLogError>,
    ) -> Result<T, PgWatchLogError> {
        match result {
            Ok(value) => {
                self.client.commit().await.map_err(pg)?;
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

#[cfg(all(test, feature = "pg-tests"))]
mod unanswered_test;

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio_postgres::error::SqlState;

    use super::{PgWatchLog, PgWatchLogError, Reading, StoreFailure, Unanswered, WatchLog, class};

    #[test]
    fn a_missing_answer_loses_the_session_and_is_unanswered() {
        let statement = PgWatchLogError::Unanswered(Unanswered::Statement(Duration::from_secs(30)));
        let commit = PgWatchLogError::Unanswered(Unanswered::Commit(None));
        for (error, may_have_committed) in [(statement, false), (commit, true)] {
            assert!(!error.keeps_session(), "{error:?}");
            assert_eq!(PgWatchLog::failure(&error), StoreFailure::Unanswered);
            assert_eq!(error.may_have_committed(), may_have_committed, "{error:?}");
        }
    }

    #[test]
    fn lost_connections_and_transient_codes_are_retried() {
        for reading in [Reading::Closed, Reading::Io, Reading::PoolTimeout] {
            assert_eq!(class(&reading), StoreFailure::Retry, "{reading:?}");
        }
        for code in [
            SqlState::CONNECTION_FAILURE,
            SqlState::ADMIN_SHUTDOWN,
            SqlState::CRASH_SHUTDOWN,
            SqlState::CANNOT_CONNECT_NOW,
            SqlState::TOO_MANY_CONNECTIONS,
            SqlState::T_R_SERIALIZATION_FAILURE,
            SqlState::T_R_DEADLOCK_DETECTED,
        ] {
            assert_eq!(
                class(&Reading::Code(code.clone())),
                StoreFailure::Retry,
                "{code:?}"
            );
        }
    }

    #[test]
    fn other_errors_are_permanent() {
        for reading in [
            Reading::Other,
            Reading::PoolOther,
            Reading::Code(SqlState::UNIQUE_VIOLATION),
        ] {
            assert_eq!(class(&reading), StoreFailure::Permanent, "{reading:?}");
        }
    }
}
