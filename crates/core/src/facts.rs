//! The plane's facts table (#545, #2494): the append-only store of the facts the plane is given,
//! in the `facts` table the embedded migration tree creates, kept apart from the job log and
//! with no retention. Each row is one one-record OTLP export request, as the protobuf bytes of
//! [`otlp::to_bytes`], with its signal, the item it names and the bytes' SHA-256.
//!
//! - **Splitting.** An append, [`PgFacts::append`] or the crate's `append_in`, takes export
//!   requests, splits each with [`otlp::split`] and keeps every record whose fact decoded.
//!   Splitting, decoding, encoding and hashing all happen before any statement runs.
//! - **Refusals.** A record that does not decode is refused, as a [`Refusal`] naming its request
//!   and its place in it; the other records of its request are stored. A refused record never
//!   reaches the database.
//! - **Dedupe.** The bytes' SHA-256 is unique: an exact copy is stored once and reported as
//!   already there, while a copy that differs in any byte, such as a live and a reconstructed
//!   copy of one fact, gets a row of its own. Choosing between copies is left to the readers.
//! - **Sequencing.** Every row's `feed_id` is a UUIDv7 from one sequence. Each append locks the
//!   one-row `facts_head` `FOR UPDATE`, takes the ids after the head's with [`next_id`], and in
//!   one statement inserts and advances the head to the greatest id it stored. A second
//!   appender waits for the first to commit and then gets later ids, so `feed_id` order is
//!   commit order. The head is never pruned.
//! - **Lock order.** `facts_head` is the last lock a transaction takes but the job log's head:
//!   after the job queue's lock and every row lock, and immediately before the first call that
//!   takes the job log's head, with no other lock between them
//!   (`docs/architecture/job-log.md`, "Sequencing").
//!   Only the isolation level is checked in code.
//! - **Reading.** [`PgFacts::page`] reads the rows after a feed id, in feed order, as bytes, and
//!   [`PgFacts::every`] reads every row in feed order, page by page, until a short page.
//!   [`PgFacts::item`] reads one item's rows in feed order over the `facts_item` index, decodes
//!   them and skips a row that does not decode, with a warning; it is the [`ItemFacts`] reader
//!   the plane's merge builds its facts over.
//! - **Serving.** [`FactsServiceImpl`] serves `mintswarm.facts.v1.FactsService` over the store:
//!   `ListFacts` pages the rows after a feed-id cursor, `GetReport` folds every row through
//!   `rules::metrics` into the report `tool metrics report` prints; `GetTotals` serves the
//!   totals snapshot from the totals read and the telemetry sink.
//! - **Plane facts.** [`plane`] builds the facts the plane writes about its own acts, with
//!   provenance `live` and source `plane`, keyed by the tracker and issue number the caller
//!   gives; a plane job's handler hands them to its job's completion or failure, which appends
//!   them in the queue's locked transaction.
//! - **No update or delete.** The store has no statement that updates or deletes a `facts` row,
//!   and no retention.

#[cfg(all(test, feature = "pg-tests"))]
mod in_tx_test;
pub mod plane;
#[cfg(test)]
mod plane_test;
mod service;
#[cfg(test)]
mod service_test;

pub use service::FactsServiceImpl;

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use deadpool_postgres::{Pool, PoolError};
use mintswarm_domain::facts::ids::ItemKey;
use mintswarm_domain::facts::{Fact, Signal};
use mintswarm_proto::otlp::{self, Export};
use uuid::Uuid;

use crate::limited::{Ending, LimitedTx, SessionFailure};
use crate::queue::{LOCK_IDLE_DEFAULT, LimitedClient, LockBounds, StatementError, Unanswered};
use crate::watch::{WatchError, next_id};

/// How long [`PgFacts::append`] waits for the head lock by default: five seconds.
pub const DEFAULT_LOCK_WAIT: Duration = Duration::from_secs(5);

/// The transaction's isolation level, read before anything is written.
const ISOLATION: &str = "SELECT current_setting('transaction_isolation')";

/// The isolation level every appending transaction must run at.
const READ_COMMITTED: &str = "read committed";

/// Locks the head row and reads the newest `feed_id` ever given.
const LOCK_HEAD: &str = "SELECT feed_id FROM mintswarm.facts_head FOR UPDATE";

/// Stores one row per entry of `$1`, the `feed_id`s, ascending, with the signals `$2`, the
/// items `$3`, the hashes `$4` and the bytes `$5` at the same places, unless its hash is already
/// stored; advances the head to the greatest `feed_id` stored, and leaves it when none was; and
/// gives the number of rows stored, in one statement.
const APPEND: &str = "WITH added AS (\
         SELECT * FROM unnest($1::uuid[], $2::text[], $3::text[], $4::bytea[], $5::bytea[]) \
         AS a(feed_id, signal, item, sha256, bytes)), \
     stored AS (\
         INSERT INTO mintswarm.facts (feed_id, signal, item, sha256, bytes) \
         SELECT a.feed_id, a.signal, a.item, a.sha256, a.bytes FROM added a ORDER BY a.feed_id \
         ON CONFLICT (sha256) DO NOTHING \
         RETURNING feed_id), \
     head AS (\
         UPDATE mintswarm.facts_head \
         SET feed_id = (SELECT s.feed_id FROM stored s ORDER BY s.feed_id DESC LIMIT 1) \
         WHERE EXISTS (SELECT 1 FROM stored)) \
     SELECT count(*) FROM stored";

/// The rows after `feed_id` `$1`, or from the oldest when `$1` is null, in feed order, at most
/// `$2`.
const PAGE: &str = "SELECT feed_id, signal, bytes FROM mintswarm.facts \
     WHERE $1::uuid IS NULL OR feed_id > $1::uuid ORDER BY feed_id LIMIT $2::bigint";

/// The rows of the item `$1`, in feed order.
const ITEM: &str =
    "SELECT feed_id, signal, bytes FROM mintswarm.facts WHERE item = $1 ORDER BY feed_id";

/// Why a [`PgFacts`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum PgFactsError {
    /// No connection could be taken from the pool.
    #[error("no connection to the facts database")]
    Pool(#[source] PoolError),
    /// The database refused a statement, or the connection failed; a lock wait that ran out
    /// too.
    #[error("the facts database failed")]
    Query(#[source] tokio_postgres::Error),
    /// The database did not answer in time, and the connection is closed. A commit may have
    /// happened all the same ([`PgFactsError::may_have_committed`]).
    #[error(transparent)]
    Unanswered(Unanswered),
    /// The appending transaction does not run at READ COMMITTED; nothing was written.
    #[error("the facts table needs a read committed transaction, not {found}")]
    Isolation {
        /// The isolation level the transaction runs at.
        found: String,
    },
    /// No `feed_id` can follow the head's.
    #[error("cannot make the next feed_id")]
    Id(#[source] WatchError),
    /// A stored row the store cannot read: a signal other than `span` or `log`.
    #[error("a stored fact has the unknown signal `{0}`")]
    Signal(String),
}

impl PgFactsError {
    /// Whether what the call sent may have been committed all the same: true only for a commit
    /// that got no answer.
    pub fn may_have_committed(&self) -> bool {
        matches!(self, Self::Unanswered(error) if error.may_have_committed())
    }
}

impl SessionFailure for PgFactsError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Query(error) => error.code().is_some(),
            Self::Pool(_) | Self::Unanswered(_) => false,
            _ => true,
        }
    }
}

impl From<StatementError> for PgFactsError {
    fn from(error: StatementError) -> Self {
        match error {
            StatementError::Postgres(error) => Self::Query(error),
            StatementError::Unanswered(error) => Self::Unanswered(error),
        }
    }
}

/// A record an append refused, because its fact did not decode.
#[derive(Clone, Debug, PartialEq)]
pub struct Refusal {
    /// The record's request: its zero-based place among the requests appended.
    pub request: usize,
    /// The record's zero-based place in its request, as [`otlp::split`] counts it.
    pub record: usize,
    /// Why its fact did not decode.
    pub error: otlp::Error,
}

/// What an append did with the records of its requests.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FactsAppended {
    /// The records stored as new rows.
    pub stored: u64,
    /// The records whose exact copy was already stored, or came earlier in the same call.
    pub already: u64,
    /// The records refused, in request and record order.
    pub refused: Vec<Refusal>,
}

/// A row of the facts table, read back by [`PgFacts::page`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredFact {
    /// The row's place in the feed.
    pub feed_id: Uuid,
    /// The signal of the record.
    pub signal: Signal,
    /// The protobuf bytes of the one-record request, as [`otlp::to_bytes`] gave them.
    pub bytes: Vec<u8>,
}

/// One record ready to store.
struct Row {
    signal: &'static str,
    item: String,
    sha256: [u8; 32],
    bytes: Vec<u8>,
}

/// The rows of `exports` to store, each exact copy once, the count of copies dropped, and the
/// refusals, before any statement runs.
fn prepare(exports: &[Export]) -> (Vec<Row>, u64, Vec<Refusal>) {
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    let mut copies = 0;
    let mut refused = Vec::new();
    for (request, export) in exports.iter().enumerate() {
        for record in otlp::split(export) {
            match record.fact {
                Ok(fact) => {
                    let bytes = otlp::to_bytes(&record.export);
                    let sha256 = otlp::sha256(&bytes);
                    if !seen.insert(sha256) {
                        copies += 1;
                        continue;
                    }
                    rows.push(Row {
                        signal: record.export.signal().as_str(),
                        item: fact.item().key().to_string(),
                        sha256,
                        bytes,
                    });
                }
                Err(error) => refused.push(Refusal {
                    request,
                    record: record.index,
                    error,
                }),
            }
        }
    }
    (rows, copies, refused)
}

/// The signal a row stores as `text`.
fn signal(text: &str) -> Result<Signal, PgFactsError> {
    match text {
        "span" => Ok(Signal::Span),
        "log" => Ok(Signal::Log),
        other => Err(PgFactsError::Signal(other.to_owned())),
    }
}

/// The reader of one item's stored facts, in feed order: [`PgFacts::item`], or a test's own.
pub trait ItemFacts: Send + Sync {
    /// The decoded facts of the item `key`, in feed order; the failure's text when the read
    /// fails.
    fn item_facts<'a>(
        &'a self,
        key: &'a ItemKey,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<Fact>, String>> + Send + 'a>>;
}

impl ItemFacts for PgFacts {
    fn item_facts<'a>(
        &'a self,
        key: &'a ItemKey,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<Fact>, String>> + Send + 'a>> {
        Box::pin(async move { self.item(key).await.map_err(|error| error.to_string()) })
    }
}

/// The facts table over one database.
#[derive(Clone, Debug)]
pub struct PgFacts {
    pool: Pool,
    /// The lock wait of [`PgFacts::append`], and every answer limit of the store.
    bounds: LockBounds,
}

impl PgFacts {
    /// The store over `pool`'s database, whose own-transaction appends wait at most
    /// [`DEFAULT_LOCK_WAIT`] for the head lock. Each answer is waited for no longer than that
    /// lock wait and the queue's answer margin.
    pub fn new(pool: Pool) -> Self {
        Self {
            pool,
            bounds: LockBounds::new(DEFAULT_LOCK_WAIT, LOCK_IDLE_DEFAULT),
        }
    }

    /// The store whose own-transaction appends wait at most `lock_wait`, rounded up to whole
    /// milliseconds and at least 1, for the head lock, with the answer limits that follow.
    #[must_use]
    pub fn with_lock_wait(self, lock_wait: Duration) -> Self {
        Self {
            bounds: self.bounds.with_limits(lock_wait, LOCK_IDLE_DEFAULT),
            ..self
        }
    }

    /// Appends the records of `exports` in the transaction open on `client`, the connection of a
    /// [`LimitedTx`] or of a locked transaction of the job queue.
    ///
    /// The contract:
    ///
    /// 1. Each request is split with [`otlp::split`]. A record whose fact does not decode is a
    ///    [`Refusal`]; every other record is encoded with [`otlp::to_bytes`] and hashed with
    ///    [`otlp::sha256`], and a second record with the same hash in the same call counts as
    ///    already there. All of this happens before any statement; with nothing to store, no
    ///    statement is sent and no lock is taken.
    /// 2. The transaction must be READ COMMITTED. The first statement reads the level and
    ///    returns [`PgFactsError::Isolation`] for any other, without writing.
    /// 3. `facts_head` is the last lock the transaction takes but the job log's head. The caller
    ///    takes the job queue's lock and its row locks first, calls `append_in` immediately
    ///    before its first call that takes the job log's head, and takes no other lock between
    ///    them.
    /// 4. In order: both statements are prepared, the head row is locked, the `feed_id`s are made
    ///    after it in record order, and one statement inserts each record unless its hash is
    ///    stored and advances the head to the greatest id stored. The head row is locked for two
    ///    round trips whatever the number of records.
    /// 5. Commit or rollback is the caller's: nothing is visible before the commit, and a
    ///    rollback leaves no trace.
    pub(crate) async fn append_in(
        client: &LimitedClient,
        exports: &[Export],
    ) -> Result<FactsAppended, PgFactsError> {
        let (rows, copies, refused) = prepare(exports);
        if rows.is_empty() {
            return Ok(FactsAppended {
                stored: 0,
                already: copies,
                refused,
            });
        }
        let found: String = client.query_one(ISOLATION, &[]).await?.get(0);
        if found != READ_COMMITTED {
            return Err(PgFactsError::Isolation { found });
        }
        let lock = client.prepare_cached(LOCK_HEAD).await?;
        let append = client.prepare_cached(APPEND).await?;
        let mut last: Option<Uuid> = client.query_one(&lock, &[]).await?.get(0);
        let mut ids = Vec::with_capacity(rows.len());
        for _ in &rows {
            let feed_id = next_id(last).map_err(PgFactsError::Id)?;
            ids.push(feed_id);
            last = Some(feed_id);
        }
        let signals: Vec<&str> = rows.iter().map(|row| row.signal).collect();
        let items: Vec<&str> = rows.iter().map(|row| row.item.as_str()).collect();
        let hashes: Vec<&[u8]> = rows.iter().map(|row| row.sha256.as_slice()).collect();
        let bytes: Vec<&[u8]> = rows.iter().map(|row| row.bytes.as_slice()).collect();
        let count: i64 = client
            .query_one(&append, &[&ids, &signals, &items, &hashes, &bytes])
            .await?
            .get(0);
        let stored = u64::try_from(count).unwrap_or_default();
        let decoded = u64::try_from(rows.len()).unwrap_or(u64::MAX);
        Ok(FactsAppended {
            stored,
            already: copies + decoded.saturating_sub(stored),
            refused,
        })
    }

    /// Appends the records of `exports` as `PgFacts::append_in` does, in a READ COMMITTED
    /// transaction of its own that waits at most the store's lock wait for the head lock, and
    /// commits it, for a caller that appends facts alone. Each answer is waited for no longer
    /// than that lock wait and the queue's answer margin. A commit that got no answer is
    /// [`PgFactsError::Unanswered`] for which [`PgFactsError::may_have_committed`] is true.
    pub async fn append(&self, exports: &[Export]) -> Result<FactsAppended, PgFactsError> {
        let object = self.pool.get().await.map_err(PgFactsError::Pool)?;
        let tx = LimitedTx::begin(object, &self.bounds.tx_limits(false)).await?;
        let appended = Self::append_in(tx.client(), exports)
            .await
            .map(Ending::Commit);
        tx.end(appended).await
    }

    /// The committed rows after `after`, or from the oldest when it is `None`, in feed order,
    /// at most `limit`.
    pub async fn page(
        &self,
        after: Option<Uuid>,
        limit: u32,
    ) -> Result<Vec<StoredFact>, PgFactsError> {
        let object = self.pool.get().await.map_err(PgFactsError::Pool)?;
        let client = LimitedClient::new(object, self.bounds.statement_limit());
        let rows = client.query(PAGE, &[&after, &i64::from(limit)]).await?;
        rows.iter()
            .map(|row| {
                let text: String = row.try_get("signal").map_err(PgFactsError::Query)?;
                Ok(StoredFact {
                    feed_id: row.try_get("feed_id").map_err(PgFactsError::Query)?,
                    signal: signal(&text)?,
                    bytes: row.try_get("bytes").map_err(PgFactsError::Query)?,
                })
            })
            .collect()
    }

    /// The committed facts of the item `key`, in feed order, over the `facts_item` index, each
    /// row decoded with [`otlp::decode_bytes`]; a row that does not decode is skipped with a
    /// warning, as `GetReport` skips it.
    pub async fn item(&self, key: &ItemKey) -> Result<Vec<Fact>, PgFactsError> {
        let object = self.pool.get().await.map_err(PgFactsError::Pool)?;
        let client = LimitedClient::new(object, self.bounds.statement_limit());
        Self::item_in(&client, key).await
    }

    /// [`PgFacts::item`] on `client`, such as the connection of a locked transaction of the job
    /// queue: it takes no lock, and sees what that transaction sees.
    pub(crate) async fn item_in(
        client: &LimitedClient,
        key: &ItemKey,
    ) -> Result<Vec<Fact>, PgFactsError> {
        let rows = client.query(ITEM, &[&key.to_string()]).await?;
        let mut facts = Vec::with_capacity(rows.len());
        for row in &rows {
            let text: String = row.try_get("signal").map_err(PgFactsError::Query)?;
            let bytes: Vec<u8> = row.try_get("bytes").map_err(PgFactsError::Query)?;
            match otlp::decode_bytes(signal(&text)?, &bytes) {
                Ok(fact) => facts.push(fact),
                Err(failure) => {
                    tracing::warn!(error = %failure, "a stored fact does not decode");
                }
            }
        }
        Ok(facts)
    }

    /// Every committed row, in feed order: [`PgFacts::page`] from the oldest, each page after the
    /// last row of the one before, at most `page_rows` rows a page (0 reads as 1), until a page
    /// shorter than `page_rows`, an empty one included.
    pub async fn every(&self, page_rows: u32) -> Result<Vec<StoredFact>, PgFactsError> {
        let page_rows = page_rows.max(1);
        let mut rows = Vec::new();
        let mut after = None;
        loop {
            let page = self.page(after, page_rows).await?;
            let short = page.len() < usize::try_from(page_rows).unwrap_or(usize::MAX);
            after = page.last().map(|row| row.feed_id).or(after);
            rows.extend(page);
            if short {
                return Ok(rows);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use mintswarm_domain::facts::Signal;

    use super::{APPEND, ISOLATION, ITEM, LOCK_HEAD, PAGE, PgFactsError, signal};

    const ALL: &[&str] = &[ISOLATION, LOCK_HEAD, APPEND, PAGE, ITEM];

    #[test]
    fn every_table_is_named_in_full() {
        for text in ALL {
            for keyword in ["FROM ", "INTO ", "UPDATE ", "JOIN ", "USING "] {
                for (at, _) in text.match_indices(keyword) {
                    let rest = &text[at + keyword.len()..];
                    assert!(!rest.starts_with("facts"), "{keyword}in {text}");
                }
            }
            if text.contains("facts") {
                assert!(text.contains("mintswarm.facts"), "{text}");
            }
        }
        assert!(LOCK_HEAD.contains("mintswarm.facts_head"));
        assert!(APPEND.contains("INTO mintswarm.facts "));
        assert!(APPEND.contains("UPDATE mintswarm.facts_head"));
        assert!(PAGE.contains("FROM mintswarm.facts "));
        assert!(ITEM.contains("FROM mintswarm.facts "));
    }

    #[test]
    fn the_store_reads_no_now() {
        for text in ALL {
            assert!(!text.contains("now()"), "{text}");
        }
    }

    /// The store has no statement that updates or deletes a `facts` row: its only update is of
    /// the head row.
    #[test]
    fn no_statement_updates_or_deletes_a_fact() {
        for text in ALL {
            assert!(!text.to_uppercase().contains("DELETE"), "{text}");
            for (at, _) in text.match_indices("UPDATE ") {
                assert!(
                    text[at..].starts_with("UPDATE mintswarm.facts_head "),
                    "{text}"
                );
            }
        }
    }

    #[test]
    fn a_stored_signal_reads_back() {
        for kept in [Signal::Span, Signal::Log] {
            assert_eq!(signal(kept.as_str()).unwrap(), kept);
        }
        assert!(matches!(signal("metric"), Err(PgFactsError::Signal(_))));
    }
}
