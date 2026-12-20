//! The corpus files, the writer's lock and the schema, design #848 §6.1 and §6.2.
//!
//! A [`CorpusWriter`] holds an exclusive `flock` on `corpus.lock` for as long as it lives and
//! owns the one read-write connection to `corpus.sqlite`, which runs in write-ahead logging
//! mode. A [`CorpusReader`] opens the file read-only, never takes the lock, and sees the last
//! committed change. The file records its source kind and schema version in `meta`; a writer
//! asked for another kind or finding another version rebuilds the file empty, never merges.
//!
//! Besides the items, documents and chunks, the schema holds each chunk's vector in the
//! sqlite-vec table `chunk_vectors`, the `embeddings` cache of vectors by model and text hash,
//! and `meta.model`, the model of every vector in the file (§6.2, §6.4). A writer keeps chunks
//! and vectors one to one in each change's transaction, and search refuses while `meta.model` is
//! not the embedder's model.

use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use mintswarm_domain::ids::{IssueNumber, TrackerKey};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior};

use super::apply::{Applied, Change, apply_in};
use super::embed::{EmbedError, Embedder};
use super::lexical::{Filters, LexicalHit, lexical};
use super::search::{SearchHit, search};
use super::stored::AuthorRow;
use super::trackers::{self, SyncedTracker};
use super::vectors::{self, follow, sync_model};
use super::{CORPUS_FILE, LOCK_FILE};
use crate::file_lock::FileLock;

/// The version of the schema below. A file of another version is rebuilt by a writer and
/// refused by a reader.
pub const SCHEMA_VERSION: i64 = 3;

/// The mode `corpus.lock` is created with.
const LOCK_MODE: u32 = 0o600;

/// How long a connection waits for another connection's lock on the database.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The schema, every table but the virtual ones `STRICT`. `chunks_fts` indexes `chunks.text` as
/// external content, kept in step by the three triggers; `chunk_id` is never reused.
/// `chunk_vectors` holds one cosine vector per chunk with the chunk's filter columns as vec0
/// metadata, `''` for no type since vec0 stores no NULL; the writer keeps it in step.
/// `embeddings` caches every vector made, by model and text hash; `meta.model` is NULL until the
/// first write. A comment document's `author` and `created_at` are its login and creation time,
/// NULL for every other document.
const SCHEMA: &str = "
CREATE TABLE meta (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    source TEXT NOT NULL,
    seq INTEGER NOT NULL,
    trackers TEXT,
    full_pass_at TEXT,
    schema_version INTEGER NOT NULL,
    model TEXT
) STRICT;

CREATE TABLE items (
    tracker_key TEXT NOT NULL,
    number INTEGER NOT NULL,
    role TEXT NOT NULL,
    type TEXT,
    state TEXT NOT NULL,
    title TEXT NOT NULL,
    milestone TEXT,
    labels TEXT NOT NULL,
    author_trusted INTEGER NOT NULL,
    url TEXT NOT NULL,
    first_seq INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    deleted INTEGER NOT NULL,
    PRIMARY KEY (tracker_key, number)
) STRICT;

CREATE TABLE edges (
    tracker_key TEXT NOT NULL,
    number INTEGER NOT NULL,
    kind TEXT NOT NULL,
    target_tracker TEXT NOT NULL,
    target_number INTEGER NOT NULL,
    PRIMARY KEY (tracker_key, number, kind, target_tracker, target_number)
) STRICT;

CREATE TABLE documents (
    tracker_key TEXT NOT NULL,
    number INTEGER NOT NULL,
    part TEXT NOT NULL,
    text_sha256 TEXT NOT NULL,
    seq INTEGER NOT NULL,
    deleted INTEGER NOT NULL,
    author TEXT,
    created_at TEXT,
    PRIMARY KEY (tracker_key, number, part)
) STRICT;

CREATE TABLE chunks (
    chunk_id INTEGER PRIMARY KEY AUTOINCREMENT,
    tracker_key TEXT NOT NULL,
    number INTEGER NOT NULL,
    part TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    text TEXT NOT NULL,
    text_sha256 TEXT NOT NULL,
    type TEXT,
    state TEXT NOT NULL,
    role TEXT NOT NULL
) STRICT;

CREATE UNIQUE INDEX chunks_document ON chunks (tracker_key, number, part, ordinal);

CREATE VIRTUAL TABLE chunks_fts USING fts5(text, content = 'chunks', content_rowid = 'chunk_id');

CREATE TRIGGER chunks_ai AFTER INSERT ON chunks BEGIN
    INSERT INTO chunks_fts (rowid, text) VALUES (new.chunk_id, new.text);
END;

CREATE TRIGGER chunks_ad AFTER DELETE ON chunks BEGIN
    INSERT INTO chunks_fts (chunks_fts, rowid, text) VALUES ('delete', old.chunk_id, old.text);
END;

CREATE TRIGGER chunks_au AFTER UPDATE OF text ON chunks BEGIN
    INSERT INTO chunks_fts (chunks_fts, rowid, text) VALUES ('delete', old.chunk_id, old.text);
    INSERT INTO chunks_fts (rowid, text) VALUES (new.chunk_id, new.text);
END;

CREATE VIRTUAL TABLE chunk_vectors USING vec0(
    chunk_id INTEGER PRIMARY KEY,
    embedding float[384] distance_metric=cosine,
    tracker_key TEXT,
    number INTEGER,
    type TEXT,
    state TEXT,
    role TEXT
);

CREATE TABLE embeddings (
    model TEXT NOT NULL,
    text_sha256 TEXT NOT NULL,
    vector BLOB NOT NULL,
    PRIMARY KEY (model, text_sha256)
) STRICT;

CREATE TABLE authors (
    tracker_key TEXT NOT NULL,
    login TEXT NOT NULL,
    trusted INTEGER NOT NULL,
    read_at TEXT NOT NULL,
    PRIMARY KEY (tracker_key, login)
) STRICT;
";

/// The kind of corpus source a file was filled from. The two sequence spaces differ, so a file
/// is only ever filled from one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceKind {
    /// The GitHub source, with local sequence numbers.
    GitHub,
    /// The plane feed, with the plane's own sequence numbers.
    Plane,
}

impl SourceKind {
    /// The kind's name, as `meta.source` records it.
    pub const fn as_str(self) -> &'static str {
        match self {
            SourceKind::GitHub => "github",
            SourceKind::Plane => "plane",
        }
    }
}

impl std::fmt::Display for SourceKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What went wrong with the corpus.
#[derive(Debug, thiserror::Error)]
pub enum CorpusError {
    /// A file operation failed. The text is `context` alone; the underlying error is only the
    /// `source()`.
    #[error("{context}")]
    Io {
        /// What was being done.
        context: String,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// A database operation failed. The text is `context` alone; the underlying error is only
    /// the `source()`.
    #[error("{context}")]
    Sqlite {
        /// What was being done.
        context: String,
        /// The underlying error.
        #[source]
        source: rusqlite::Error,
    },
    /// Another writer, in this process or another, holds `corpus.lock`.
    #[error("the corpus lock {path} is held by another writer")]
    Locked {
        /// The lock file.
        path: PathBuf,
    },
    /// The database stays in another journal mode when write-ahead logging is asked for.
    #[error("the corpus uses journal mode `{0}`, not write-ahead logging")]
    JournalMode(String),
    /// A reader found no corpus file: nothing has been written yet.
    #[error("there is no corpus at {path}")]
    Missing {
        /// The corpus file.
        path: PathBuf,
    },
    /// A reader found a file of another schema version, 0 when it has no `meta`.
    #[error("the corpus has schema version {found}, not {expected}")]
    SchemaMismatch {
        /// The file's version.
        found: i64,
        /// This runner's version, [`SCHEMA_VERSION`].
        expected: i64,
    },
    /// A change whose sequence number is not above the last one applied.
    #[error("change {seq} is not after the last applied change {applied}")]
    Stale {
        /// The change's sequence number.
        seq: i64,
        /// `meta.seq`.
        applied: i64,
    },
    /// A document of an item that has no row yet, or whose row is marked deleted: a source sends
    /// the item's fields first.
    #[error("item {tracker_key}#{} is not in the corpus", .number.0)]
    UnknownItem {
        /// The item's tracker.
        tracker_key: TrackerKey,
        /// The item's number.
        number: IssueNumber,
    },
    /// The corpus's vectors are of another model than the embedder's: a set-up error. Search
    /// serves nothing until a write re-embeds the corpus under the embedder's model.
    #[error("the corpus vectors are of model {corpus}, not the embedder's {embedder}")]
    ModelMismatch {
        /// `meta.model`.
        corpus: String,
        /// The embedder's model.
        embedder: String,
    },
    /// The embedder failed. The text is `context` alone; the underlying error is only the
    /// `source()`.
    #[error("{context}")]
    Embed {
        /// What was being embedded.
        context: String,
        /// The underlying error.
        #[source]
        source: EmbedError,
    },
    /// A value the corpus cannot store or read: a number above `i64::MAX`, or a stored tracker
    /// key that is not one.
    #[error("unknown value `{value}` in {column}")]
    Value {
        /// The table and column, as `table.column`.
        column: &'static str,
        /// The value found.
        value: String,
    },
}

/// Map an IO error to [`CorpusError::Io`] with `what` and `path` as the context.
fn io(path: &Path, what: &str) -> impl FnOnce(std::io::Error) -> CorpusError {
    let context = format!("{what} {}", path.display());
    move |source| CorpusError::Io { context, source }
}

/// Map a database error to [`CorpusError::Sqlite`] with `context`.
pub(crate) fn sql(context: &str) -> impl FnOnce(rusqlite::Error) -> CorpusError {
    let context = context.to_owned();
    move |source| CorpusError::Sqlite { context, source }
}

/// The corpus's one writer: it holds `corpus.lock` and the read-write connection while it
/// lives.
#[derive(Debug)]
pub struct CorpusWriter {
    /// The connection, dropped before the lock.
    conn: Connection,
    /// The locked `corpus.lock`; dropping the guard releases the lock.
    _lock: FileLock,
}

impl CorpusWriter {
    /// Open the corpus in `dir` to write it from a source of `source` kind.
    ///
    /// It takes `corpus.lock` without waiting, and fails with [`CorpusError::Locked`] when
    /// another writer holds it; it never touches the runner store's lock. It creates
    /// `corpus.sqlite` when absent, in write-ahead logging mode, and in one transaction creates
    /// the schema, or rebuilds the file empty when `meta.source` is not `source` or
    /// `meta.schema_version` is not [`SCHEMA_VERSION`].
    pub fn open(dir: &Path, source: SourceKind) -> Result<CorpusWriter, CorpusError> {
        CorpusWriter::open_with(dir, source, false)
    }

    /// Open the corpus in `dir` as [`CorpusWriter::open`] does, but rebuild the file empty under
    /// the lock whatever it holds: `tool corpus sync --rebuild`.
    pub fn open_rebuilt(dir: &Path, source: SourceKind) -> Result<CorpusWriter, CorpusError> {
        CorpusWriter::open_with(dir, source, true)
    }

    /// [`CorpusWriter::open`], rebuilding the file empty when `rebuild`.
    fn open_with(
        dir: &Path,
        source: SourceKind,
        rebuild: bool,
    ) -> Result<CorpusWriter, CorpusError> {
        let lock = take_lock(dir)?;
        vectors::register()?;
        let path = dir.join(CORPUS_FILE);
        let mut conn = Connection::open(&path).map_err(sql("cannot open the corpus"))?;
        let journal_mode = conn
            .query_row("PRAGMA journal_mode = WAL", [], |row| {
                row.get::<_, String>(0)
            })
            .map_err(sql("cannot set the corpus journal mode"))?;
        if !journal_mode.eq_ignore_ascii_case("wal") {
            return Err(CorpusError::JournalMode(journal_mode));
        }
        conn.busy_timeout(BUSY_TIMEOUT)
            .map_err(sql("cannot set the corpus busy timeout"))?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql("cannot begin the corpus schema check"))?;
        if rebuild {
            create_schema(&tx, source)?;
        } else {
            ensure_schema(&tx, source)?;
        }
        tx.commit()
            .map_err(sql("cannot commit the corpus schema"))?;
        Ok(CorpusWriter { conn, _lock: lock })
    }

    /// The last applied change, `meta.seq`; 0 for an empty corpus.
    pub fn seq(&self) -> Result<i64, CorpusError> {
        read_seq(&self.conn)
    }

    /// The trackers the corpus was last synced with, `meta.trackers`; empty when NULL.
    pub fn trackers(&self) -> Result<Vec<SyncedTracker>, CorpusError> {
        read_trackers(&self.conn)
    }

    /// When the last full pass listed, `meta.full_pass_at`, by GitHub's clock; `None` when NULL.
    pub fn full_pass_at(&self) -> Result<Option<String>, CorpusError> {
        read_full_pass_at(&self.conn)
    }

    /// The connection, for the stored-state reads.
    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }

    /// End a source's pass in one transaction: write each of `authors`, by tracker, into the
    /// `authors` cache, replacing a row of the same login, set `meta.trackers` to `trackers`,
    /// and set `meta.full_pass_at` to `full_pass_at` when it is `Some`, leaving it as it was
    /// when it is `None`. `meta.seq` is not touched.
    pub fn finish_pass(
        &mut self,
        trackers: &[SyncedTracker],
        authors: &[(TrackerKey, AuthorRow)],
        full_pass_at: Option<&str>,
    ) -> Result<(), CorpusError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql("cannot begin the end of a pass"))?;
        {
            let mut insert = tx
                .prepare(
                    "INSERT INTO authors (tracker_key, login, trusted, read_at) \
                     VALUES (?1, ?2, ?3, ?4) \
                     ON CONFLICT (tracker_key, login) DO UPDATE SET \
                     trusted = excluded.trusted, read_at = excluded.read_at",
                )
                .map_err(sql("cannot write the authors cache"))?;
            for (tracker, row) in authors {
                insert
                    .execute((tracker.as_str(), &row.login, row.trusted, &row.read_at))
                    .map_err(sql("cannot write the authors cache"))?;
            }
        }
        tx.execute(
            "UPDATE meta SET trackers = ?1 WHERE id = 1",
            [trackers::to_json(trackers)],
        )
        .map_err(sql("cannot write the corpus trackers"))?;
        if let Some(at) = full_pass_at {
            tx.execute("UPDATE meta SET full_pass_at = ?1 WHERE id = 1", [at])
                .map_err(sql("cannot write the corpus full pass time"))?;
        }
        tx.commit().map_err(sql("cannot commit the end of a pass"))
    }

    /// Apply `change` in one transaction with the advance of `meta.seq`: either all of it is
    /// committed or nothing is. It returns the chunks it removed and added.
    ///
    /// In the same transaction, when `meta.model` is not `embedder`'s model, every chunk's
    /// vector is first made again under that model and `meta.model` set to it; then the vectors
    /// follow the change. A chunk text the `embeddings` cache holds under the model is never
    /// passed to `embedder`.
    pub fn apply(
        &mut self,
        change: &Change,
        embedder: &mut dyn Embedder,
    ) -> Result<Applied, CorpusError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql("cannot begin a corpus change"))?;
        sync_model(&tx, embedder)?;
        let applied = apply_in(&tx, change)?;
        follow(&tx, change, &applied, embedder)?;
        tx.commit().map_err(sql("cannot commit a corpus change"))?;
        Ok(applied)
    }

    /// The lexical query of §6.5 over the corpus as committed.
    pub fn lexical(&self, query: &str, filters: &Filters) -> Result<Vec<LexicalHit>, CorpusError> {
        lexical(&self.conn, query, filters)
    }

    /// The fused search of §6.5 over the corpus as committed; see
    /// [`crate::corpus::search::search`].
    pub fn search(
        &self,
        query: &str,
        filters: &Filters,
        limit: Option<usize>,
        embedder: &mut dyn Embedder,
    ) -> Result<Vec<SearchHit>, CorpusError> {
        search(&self.conn, query, filters, limit, embedder)
    }
}

/// A read-only view of the corpus, opened without the lock: each query sees the last committed
/// change.
#[derive(Debug)]
pub struct CorpusReader {
    conn: Connection,
}

impl CorpusReader {
    /// Open the corpus in `dir` read-only, without `corpus.lock`.
    ///
    /// It fails with [`CorpusError::Missing`] when there is no `corpus.sqlite`, and with
    /// [`CorpusError::SchemaMismatch`] when its schema version is not [`SCHEMA_VERSION`].
    pub fn open(dir: &Path) -> Result<CorpusReader, CorpusError> {
        let path = dir.join(CORPUS_FILE);
        match std::fs::symlink_metadata(&path) {
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(CorpusError::Missing { path });
            }
            Err(err) => return Err(io(&path, "cannot read")(err)),
        }
        vectors::register()?;
        let conn = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(sql("cannot open the corpus"))?;
        conn.busy_timeout(BUSY_TIMEOUT)
            .map_err(sql("cannot set the corpus busy timeout"))?;
        let found = read_meta(&conn)?.map_or(0, |(_, version)| version);
        if found != SCHEMA_VERSION {
            return Err(CorpusError::SchemaMismatch {
                found,
                expected: SCHEMA_VERSION,
            });
        }
        Ok(CorpusReader { conn })
    }

    /// The last committed change, `meta.seq`.
    pub fn seq(&self) -> Result<i64, CorpusError> {
        read_seq(&self.conn)
    }

    /// The trackers the corpus was last synced with, `meta.trackers`; empty when NULL.
    pub fn trackers(&self) -> Result<Vec<SyncedTracker>, CorpusError> {
        read_trackers(&self.conn)
    }

    /// When the last full pass listed, `meta.full_pass_at`, by GitHub's clock; `None` when NULL.
    pub fn full_pass_at(&self) -> Result<Option<String>, CorpusError> {
        read_full_pass_at(&self.conn)
    }

    /// The connection, for the stored-state reads.
    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }

    /// Begin one read transaction on the reader's connection and take its snapshot at once.
    /// While the guard lives, every read and search on the reader runs on that connection and
    /// sees the corpus as it was when the snapshot was taken, whatever a writer commits
    /// meanwhile; dropping the guard ends the transaction. A second snapshot while one lives
    /// fails with [`CorpusError::Sqlite`].
    pub fn snapshot(&self) -> Result<Snapshot<'_>, CorpusError> {
        self.conn
            .execute_batch("BEGIN DEFERRED")
            .map_err(sql("cannot begin a corpus read snapshot"))?;
        let snapshot = Snapshot { conn: &self.conn };
        // a deferred transaction takes its snapshot at its first read
        read_seq(&self.conn)?;
        Ok(snapshot)
    }

    /// The lexical query of §6.5.
    pub fn lexical(&self, query: &str, filters: &Filters) -> Result<Vec<LexicalHit>, CorpusError> {
        lexical(&self.conn, query, filters)
    }

    /// The fused search of §6.5; see [`crate::corpus::search::search`].
    pub fn search(
        &self,
        query: &str,
        filters: &Filters,
        limit: Option<usize>,
        embedder: &mut dyn Embedder,
    ) -> Result<Vec<SearchHit>, CorpusError> {
        search(&self.conn, query, filters, limit, embedder)
    }
}

/// A read transaction a [`CorpusReader`] holds, from [`CorpusReader::snapshot`]; it ends with a
/// `ROLLBACK` when dropped, since it writes nothing.
#[derive(Debug)]
pub struct Snapshot<'a> {
    conn: &'a Connection,
}

impl Drop for Snapshot<'_> {
    fn drop(&mut self) {
        // a failed rollback leaves nothing to undo: the transaction wrote nothing
        let _ = self.conn.execute_batch("ROLLBACK");
    }
}

/// The `meta.source` of the corpus in `dir`, read read-only without the lock, whatever its
/// schema version: `None` when there is no `corpus.sqlite`, or it has no `meta` row. A refusal
/// needs it before any write, since a writer rebuilds a file of another source.
pub fn stored_source(dir: &Path) -> Result<Option<String>, CorpusError> {
    let path = dir.join(CORPUS_FILE);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(io(&path, "cannot read")(err)),
    }
    let conn = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(sql("cannot open the corpus"))?;
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(sql("cannot set the corpus busy timeout"))?;
    Ok(read_meta(&conn)?.map(|(source, _)| source))
}

/// Take `dir`'s `corpus.lock` without waiting, creating it with mode 0600.
fn take_lock(dir: &Path) -> Result<FileLock, CorpusError> {
    let path = dir.join(LOCK_FILE);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(LOCK_MODE)
        .open(&path)
        .map_err(io(&path, "cannot open the corpus lock"))?;
    FileLock::try_exclusive(file)
        .map_err(io(&path, "cannot lock"))?
        .ok_or(CorpusError::Locked { path })
}

/// `meta`'s source and schema version, or `None` when the file has no `meta` table or row.
fn read_meta(conn: &Connection) -> Result<Option<(String, i64)>, CorpusError> {
    let has_meta = conn
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name = 'meta'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(sql("cannot read the corpus schema"))?;
    if has_meta == 0 {
        return Ok(None);
    }
    conn.query_row(
        "SELECT source, schema_version FROM meta WHERE id = 1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
    .map_err(sql("cannot read the corpus meta"))
}

/// `meta.trackers`, parsed.
fn read_trackers(conn: &Connection) -> Result<Vec<SyncedTracker>, CorpusError> {
    let text: Option<String> = conn
        .query_row("SELECT trackers FROM meta WHERE id = 1", [], |row| {
            row.get(0)
        })
        .map_err(sql("cannot read the corpus trackers"))?;
    trackers::parse(text.as_deref())
}

/// `meta.full_pass_at`, `None` when NULL.
fn read_full_pass_at(conn: &Connection) -> Result<Option<String>, CorpusError> {
    conn.query_row("SELECT full_pass_at FROM meta WHERE id = 1", [], |row| {
        row.get(0)
    })
    .map_err(sql("cannot read the corpus full pass time"))
}

/// `meta.seq`.
fn read_seq(conn: &Connection) -> Result<i64, CorpusError> {
    conn.query_row("SELECT seq FROM meta WHERE id = 1", [], |row| row.get(0))
        .map_err(sql("cannot read the corpus sequence number"))
}

/// Leave the schema as it is when `meta` records `source` and [`SCHEMA_VERSION`]; otherwise
/// drop every table and create the schema with `meta.seq` 0.
fn ensure_schema(tx: &Transaction<'_>, source: SourceKind) -> Result<(), CorpusError> {
    if let Some((found, version)) = read_meta(tx)?
        && found == source.as_str()
        && version == SCHEMA_VERSION
    {
        return Ok(());
    }
    create_schema(tx, source)
}

/// Drop every table and create the schema with `meta.seq` 0.
fn create_schema(tx: &Transaction<'_>, source: SourceKind) -> Result<(), CorpusError> {
    drop_all(tx)?;
    tx.execute_batch(SCHEMA)
        .map_err(sql("cannot create the corpus schema"))?;
    tx.execute(
        "INSERT INTO meta (id, source, seq, schema_version) VALUES (1, ?1, 0, ?2)",
        (source.as_str(), SCHEMA_VERSION),
    )
    .map_err(sql("cannot write the corpus meta"))?;
    Ok(())
}

/// Drop every table: the virtual tables first, which take their shadow tables with them, then
/// the rest but SQLite's own. Indexes and triggers go with their tables.
fn drop_all(tx: &Transaction<'_>) -> Result<(), CorpusError> {
    let names = |query: &str| -> Result<Vec<String>, CorpusError> {
        let mut statement = tx
            .prepare(query)
            .map_err(sql("cannot list the corpus tables"))?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(sql("cannot list the corpus tables"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(sql("cannot list the corpus tables"))
    };
    let virtual_tables = names(
        "SELECT name FROM sqlite_schema WHERE type = 'table' \
         AND sql LIKE 'CREATE VIRTUAL TABLE%'",
    )?;
    for name in virtual_tables {
        drop_table(tx, &name)?;
    }
    let tables = names(
        "SELECT name FROM sqlite_schema WHERE type = 'table' \
         AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'",
    )?;
    for name in tables {
        drop_table(tx, &name)?;
    }
    Ok(())
}

/// Drop the table `name`, quoted as an identifier.
fn drop_table(tx: &Transaction<'_>, name: &str) -> Result<(), CorpusError> {
    let quoted = name.replace('"', "\"\"");
    tx.execute_batch(&format!("DROP TABLE IF EXISTS \"{quoted}\""))
        .map_err(sql("cannot drop a corpus table"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_writer_frees_the_lock_while_a_copy_is_open() {
        let dir = tempfile::TempDir::new().unwrap();
        let writer = CorpusWriter::open(dir.path(), SourceKind::GitHub).unwrap();
        // the copy a child being spawned holds until it execs
        let copy = writer._lock.file().try_clone().unwrap();

        drop(writer);
        CorpusWriter::open(dir.path(), SourceKind::GitHub).unwrap();
        drop(copy);
    }
}
