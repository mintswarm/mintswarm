//! What `msw-tracker` serves from the corpus beyond the stored reads of [`super::stored`], design
//! #848 §11: the file's source kind, an item's `first_seq`, one chunk by id, for a search row's
//! snippet, and an item's comment authors and times, for `view`. [`super::store::CorpusReader`]
//! exposes each over its connection.

use std::collections::BTreeMap;

use mintswarm_domain::ids::{IssueNumber, TrackerKey};
use rusqlite::{Connection, OptionalExtension};

use super::lexical::item_key;
use super::store::{CorpusError, CorpusReader, sql};
use super::stored::{StoredChunk, item_chunks};

/// A comment's stored author and time; either is `None` when the source gave none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommentMetaRow {
    /// The author's login.
    pub author: Option<String>,
    /// When the comment was created.
    pub created_at: Option<String>,
}

/// One stored chunk with its item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServedChunk {
    /// The item's tracker.
    pub tracker_key: TrackerKey,
    /// The item's number.
    pub number: IssueNumber,
    /// The chunk.
    pub chunk: StoredChunk,
}

/// `number` as SQLite stores it.
fn int(number: &IssueNumber) -> Result<i64, CorpusError> {
    i64::try_from(number.0).map_err(|_| CorpusError::Value {
        column: "items.number",
        value: number.0.to_string(),
    })
}

/// `meta.source`.
pub(crate) fn source(conn: &Connection) -> Result<String, CorpusError> {
    conn.query_row("SELECT source FROM meta WHERE id = 1", [], |row| row.get(0))
        .map_err(sql("cannot read the corpus source"))
}

/// The `first_seq` of `tracker#number`, or `None` when the corpus has no row for it.
pub(crate) fn first_seq(
    conn: &Connection,
    tracker: &TrackerKey,
    number: &IssueNumber,
) -> Result<Option<i64>, CorpusError> {
    conn.query_row(
        "SELECT first_seq FROM items WHERE tracker_key = ?1 AND number = ?2",
        (tracker.as_str(), int(number)?),
        |row| row.get(0),
    )
    .optional()
    .map_err(sql("cannot read an item's first sequence number"))
}

/// The chunk `chunk_id` with its item, or `None` when there is no such chunk.
pub(crate) fn chunk(conn: &Connection, chunk_id: i64) -> Result<Option<ServedChunk>, CorpusError> {
    let row: Option<(String, i64, String, i64)> = conn
        .query_row(
            "SELECT tracker_key, number, part, ordinal FROM chunks WHERE chunk_id = ?1",
            [chunk_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(sql("cannot read a chunk"))?;
    let Some((tracker_key, number, part, ordinal)) = row else {
        return Ok(None);
    };
    let (tracker_key, number) =
        item_key(tracker_key, number, ("chunks.tracker_key", "chunks.number"))?;
    let found = item_chunks(conn, &tracker_key, &number)?
        .into_iter()
        .find(|chunk| chunk.ordinal == ordinal && chunk.part.to_string() == part);
    Ok(found.map(|chunk| ServedChunk {
        tracker_key,
        number,
        chunk,
    }))
}

/// The author and time of each live comment document of `tracker#number`, by comment id.
pub(crate) fn comment_meta(
    conn: &Connection,
    tracker: &TrackerKey,
    number: &IssueNumber,
) -> Result<BTreeMap<u64, CommentMetaRow>, CorpusError> {
    let mut statement = conn
        .prepare(
            "SELECT part, author, created_at FROM documents \
             WHERE tracker_key = ?1 AND number = ?2 AND deleted = 0 AND part LIKE 'comment:%'",
        )
        .map_err(sql("cannot read an item's comment authors"))?;
    let rows = statement
        .query_map((tracker.as_str(), int(number)?), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(sql("cannot read an item's comment authors"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql("cannot read an item's comment authors"))?;
    rows.into_iter()
        .map(|(part, author, created_at)| {
            let id = part
                .strip_prefix("comment:")
                .and_then(|id| id.parse().ok())
                .ok_or_else(|| CorpusError::Value {
                    column: "documents.part",
                    value: part.clone(),
                })?;
            Ok((id, CommentMetaRow { author, created_at }))
        })
        .collect()
}

impl CorpusReader {
    /// The kind of source the file was filled from, `meta.source`.
    pub fn source(&self) -> Result<String, CorpusError> {
        source(self.conn())
    }

    /// The `first_seq` of `tracker#number`, or `None` when the corpus has no row for it.
    pub fn first_seq(
        &self,
        tracker: &TrackerKey,
        number: &IssueNumber,
    ) -> Result<Option<i64>, CorpusError> {
        first_seq(self.conn(), tracker, number)
    }

    /// The chunk `chunk_id` with its item, or `None` when there is no such chunk.
    pub fn chunk(&self, chunk_id: i64) -> Result<Option<ServedChunk>, CorpusError> {
        chunk(self.conn(), chunk_id)
    }

    /// The author and time of each live comment document of `tracker#number`, by comment id.
    pub fn comment_meta(
        &self,
        tracker: &TrackerKey,
        number: &IssueNumber,
    ) -> Result<BTreeMap<u64, CommentMetaRow>, CorpusError> {
        comment_meta(self.conn(), tracker, number)
    }
}
