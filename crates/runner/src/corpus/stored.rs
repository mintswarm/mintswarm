//! What the corpus holds, read back for a source's change detection, design #848 §7.1: an item's
//! record as `apply` wrote it, a document's text hash and chunk hashes, a parent's stored
//! children, a tracker's `authors` cache and every live document, the full pass's ledger.
//! [`super::store::CorpusReader`] and [`super::store::CorpusWriter`] expose each over their
//! connection.
//!
//! The seed's reads, design #848 §10, are on [`super::store::CorpusReader`] alone: the items an
//! item blocks, a milestone's items and an item's own chunks.

use mintswarm_domain::ArtefactKind;
use mintswarm_domain::corpus::{DocumentKey, Fields, ItemKey, ItemState, ItemType, Part};
use mintswarm_domain::ids::{IssueNumber, TrackerKey};
use mintswarm_domain::project::TrackerRole;
use rusqlite::{Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use super::apply::{Edge, EdgeKind, ItemRecord};
use super::store::{CorpusError, CorpusReader, sql};

/// An item's stored record, with whether its row is marked deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredItem {
    /// The record, its edges in [`sort_edges`] order.
    pub record: ItemRecord,
    /// Whether the row is marked deleted.
    pub deleted: bool,
}

/// A document's stored hashes, with whether its row is marked deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredDocument {
    /// The SHA-256 of its text, in lowercase hexadecimal.
    pub text_sha256: String,
    /// The SHA-256 of each of its chunks' text, in ordinal order.
    pub chunk_sha256: Vec<String>,
    /// Whether the row is marked deleted.
    pub deleted: bool,
}

/// One row of the `authors` cache: whether a login's permission on the tracker can write, and
/// when it was read, by GitHub's clock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorRow {
    /// The login, in ASCII lower case.
    pub login: String,
    /// Whether the permission read can write.
    pub trusted: bool,
    /// When it was read, as `YYYY-MM-DDTHH:MM:SSZ`.
    pub read_at: String,
}

/// One chunk of an item's document, as stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredChunk {
    /// The part of the item the chunk's document holds.
    pub part: Part,
    /// The chunk's place in its document, from 0.
    pub ordinal: i64,
    /// The chunk's text, its prefix included.
    pub text: String,
}

/// The SHA-256 of `text`, in lowercase hexadecimal, as the store records it.
pub fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `edges` in one order: by kind name, then target tracker, then target number.
pub fn sort_edges(edges: &mut [Edge]) {
    edges.sort_by(|a, b| {
        (a.kind.as_str(), &a.target_tracker, a.target_number.0).cmp(&(
            b.kind.as_str(),
            &b.target_tracker,
            b.target_number.0,
        ))
    });
}

/// `number` as SQLite stores it.
fn int(number: &IssueNumber) -> Result<i64, CorpusError> {
    i64::try_from(number.0).map_err(|_| CorpusError::Value {
        column: "items.number",
        value: number.0.to_string(),
    })
}

/// The value named `text` among `all`, or [`CorpusError::Value`] for `column`.
fn named<T: Copy>(
    all: &[T],
    name: fn(T) -> &'static str,
    text: &str,
    column: &'static str,
) -> Result<T, CorpusError> {
    all.iter()
        .copied()
        .find(|value| name(*value) == text)
        .ok_or_else(|| CorpusError::Value {
            column,
            value: text.to_owned(),
        })
}

/// A stored tracker key, or [`CorpusError::Value`] for `column`.
fn key(text: String, column: &'static str) -> Result<TrackerKey, CorpusError> {
    TrackerKey::new(text).map_err(|error| CorpusError::Value {
        column,
        value: error.key,
    })
}

/// A stored issue number, or [`CorpusError::Value`] for `column`.
fn number(value: i64, column: &'static str) -> Result<IssueNumber, CorpusError> {
    u64::try_from(value)
        .map(IssueNumber)
        .map_err(|_| CorpusError::Value {
            column,
            value: value.to_string(),
        })
}

/// The `items` row of `tracker#number` with its edges, or `None` when there is none.
pub(crate) fn item(
    conn: &Connection,
    tracker: &TrackerKey,
    issue: &IssueNumber,
) -> Result<Option<StoredItem>, CorpusError> {
    type Row = (
        String,
        Option<String>,
        String,
        String,
        Option<String>,
        String,
        bool,
        String,
        bool,
    );
    let row: Option<Row> = conn
        .query_row(
            "SELECT role, type, state, title, milestone, labels, author_trusted, url, deleted \
             FROM items WHERE tracker_key = ?1 AND number = ?2",
            (tracker.as_str(), int(issue)?),
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                ))
            },
        )
        .optional()
        .map_err(sql("cannot read a corpus item"))?;
    let Some((role, item_type, state, title, milestone, labels, author_trusted, url, deleted)) =
        row
    else {
        return Ok(None);
    };
    let labels: Vec<String> = serde_json::from_str(&labels).map_err(|_| CorpusError::Value {
        column: "items.labels",
        value: labels.clone(),
    })?;
    let fields = Fields {
        title,
        item_type: item_type
            .map(|text| named(ItemType::ALL, ItemType::as_str, &text, "items.type"))
            .transpose()?,
        state: named(ItemState::ALL, ItemState::as_str, &state, "items.state")?,
        labels,
        milestone,
        role: named(TrackerRole::ALL, TrackerRole::as_str, &role, "items.role")?,
    };
    let mut edges = edges(conn, tracker, issue)?;
    sort_edges(&mut edges);
    Ok(Some(StoredItem {
        record: ItemRecord {
            tracker_key: tracker.clone(),
            number: issue.clone(),
            fields,
            url,
            author_trusted,
            edges,
        },
        deleted,
    }))
}

/// The `edges` rows of `tracker#number`.
fn edges(
    conn: &Connection,
    tracker: &TrackerKey,
    issue: &IssueNumber,
) -> Result<Vec<Edge>, CorpusError> {
    let mut statement = conn
        .prepare(
            "SELECT kind, target_tracker, target_number FROM edges \
             WHERE tracker_key = ?1 AND number = ?2",
        )
        .map_err(sql("cannot read an item's edges"))?;
    let rows = statement
        .query_map((tracker.as_str(), int(issue)?), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
        .map_err(sql("cannot read an item's edges"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql("cannot read an item's edges"))?;
    rows.into_iter()
        .map(|(kind, target, target_number)| {
            Ok(Edge {
                kind: named(
                    &[EdgeKind::Parent, EdgeKind::BlockedBy],
                    EdgeKind::as_str,
                    &kind,
                    "edges.kind",
                )?,
                target_tracker: key(target, "edges.target_tracker")?,
                target_number: number(target_number, "edges.target_number")?,
            })
        })
        .collect()
}

/// The stored hashes of the document `key`, or `None` when there is no row.
pub(crate) fn document(
    conn: &Connection,
    key: &DocumentKey,
) -> Result<Option<StoredDocument>, CorpusError> {
    let part = key.part.to_string();
    let params = (key.tracker_key.as_str(), int(&key.number)?, part.as_str());
    let row: Option<(String, bool)> = conn
        .query_row(
            "SELECT text_sha256, deleted FROM documents \
             WHERE tracker_key = ?1 AND number = ?2 AND part = ?3",
            params,
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(sql("cannot read a corpus document"))?;
    let Some((text_sha256, deleted)) = row else {
        return Ok(None);
    };
    let mut statement = conn
        .prepare(
            "SELECT text_sha256 FROM chunks \
             WHERE tracker_key = ?1 AND number = ?2 AND part = ?3 ORDER BY ordinal",
        )
        .map_err(sql("cannot read a document's chunks"))?;
    let chunk_sha256 = statement
        .query_map(params, |row| row.get::<_, String>(0))
        .map_err(sql("cannot read a document's chunks"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql("cannot read a document's chunks"))?;
    Ok(Some(StoredDocument {
        text_sha256,
        chunk_sha256,
        deleted,
    }))
}

/// The items of `tracker` whose stored parent edge is `tracker#parent`, ascending.
pub(crate) fn children(
    conn: &Connection,
    tracker: &TrackerKey,
    parent: &IssueNumber,
) -> Result<Vec<IssueNumber>, CorpusError> {
    let mut statement = conn
        .prepare(
            "SELECT number FROM edges WHERE tracker_key = ?1 AND kind = 'parent' \
             AND target_tracker = ?1 AND target_number = ?2 ORDER BY number",
        )
        .map_err(sql("cannot read an item's children"))?;
    let rows = statement
        .query_map((tracker.as_str(), int(parent)?), |row| row.get::<_, i64>(0))
        .map_err(sql("cannot read an item's children"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql("cannot read an item's children"))?;
    rows.into_iter()
        .map(|value| number(value, "edges.number"))
        .collect()
}

/// The `authors` rows of `tracker`, by login.
pub(crate) fn authors(
    conn: &Connection,
    tracker: &TrackerKey,
) -> Result<Vec<AuthorRow>, CorpusError> {
    let mut statement = conn
        .prepare(
            "SELECT login, trusted, read_at FROM authors WHERE tracker_key = ?1 ORDER BY login",
        )
        .map_err(sql("cannot read the authors cache"))?;
    statement
        .query_map([tracker.as_str()], |row| {
            Ok(AuthorRow {
                login: row.get(0)?,
                trusted: row.get(1)?,
                read_at: row.get(2)?,
            })
        })
        .map_err(sql("cannot read the authors cache"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql("cannot read the authors cache"))
}

/// The items with a stored `blocked_by` edge to `tracker#number`, by tracker and number.
pub(crate) fn blocking(
    conn: &Connection,
    tracker: &TrackerKey,
    issue: &IssueNumber,
) -> Result<Vec<ItemKey>, CorpusError> {
    let mut statement = conn
        .prepare(
            "SELECT tracker_key, number FROM edges WHERE kind = 'blocked_by' \
             AND target_tracker = ?1 AND target_number = ?2 ORDER BY tracker_key, number",
        )
        .map_err(sql("cannot read the items an item blocks"))?;
    let rows = statement
        .query_map((tracker.as_str(), int(issue)?), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .map_err(sql("cannot read the items an item blocks"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql("cannot read the items an item blocks"))?;
    rows.into_iter()
        .map(|(tracker_key, value)| {
            Ok(ItemKey {
                tracker_key: key(tracker_key, "edges.tracker_key")?,
                number: number(value, "edges.number")?,
            })
        })
        .collect()
}

/// The items of `tracker` whose milestone is `milestone`, deleted rows included, ascending.
pub(crate) fn milestone_items(
    conn: &Connection,
    tracker: &TrackerKey,
    milestone: &str,
) -> Result<Vec<IssueNumber>, CorpusError> {
    let mut statement = conn
        .prepare(
            "SELECT number FROM items WHERE tracker_key = ?1 AND milestone = ?2 ORDER BY number",
        )
        .map_err(sql("cannot read a milestone's items"))?;
    let rows = statement
        .query_map((tracker.as_str(), milestone), |row| row.get::<_, i64>(0))
        .map_err(sql("cannot read a milestone's items"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql("cannot read a milestone's items"))?;
    rows.into_iter()
        .map(|value| number(value, "items.number"))
        .collect()
}

/// A stored `part`, or [`CorpusError::Value`].
fn part(text: &str) -> Result<Part, CorpusError> {
    let malformed = || CorpusError::Value {
        column: "chunks.part",
        value: text.to_owned(),
    };
    if text == "item" {
        return Ok(Part::Item);
    }
    if let Some(id) = text.strip_prefix("comment:") {
        return id.parse().map(Part::Comment).map_err(|_| malformed());
    }
    if let Some(kind) = text.strip_prefix("artefact:") {
        return ArtefactKind::ALL
            .iter()
            .copied()
            .find(|known| known.as_str() == kind)
            .map(Part::Artefact)
            .ok_or_else(malformed);
    }
    Err(malformed())
}

/// Every document row not marked deleted, by tracker key, number and part: the item, then the
/// comments by id, then the artefacts.
pub(crate) fn live_documents(conn: &Connection) -> Result<Vec<DocumentKey>, CorpusError> {
    let mut statement = conn
        .prepare("SELECT tracker_key, number, part FROM documents WHERE deleted = 0")
        .map_err(sql("cannot read the live documents"))?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(sql("cannot read the live documents"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql("cannot read the live documents"))?;
    let mut keys = rows
        .into_iter()
        .map(|(tracker_key, value, stored)| {
            Ok(DocumentKey {
                tracker_key: key(tracker_key, "documents.tracker_key")?,
                number: number(value, "documents.number")?,
                part: part(&stored)?,
            })
        })
        .collect::<Result<Vec<_>, CorpusError>>()?;
    keys.sort();
    Ok(keys)
}

/// Every chunk of `tracker#number`, by part (the item first, then the comments by id, then the
/// artefacts) and ordinal. A deleted document has no chunks.
pub(crate) fn item_chunks(
    conn: &Connection,
    tracker: &TrackerKey,
    issue: &IssueNumber,
) -> Result<Vec<StoredChunk>, CorpusError> {
    let mut statement = conn
        .prepare("SELECT part, ordinal, text FROM chunks WHERE tracker_key = ?1 AND number = ?2")
        .map_err(sql("cannot read an item's chunks"))?;
    let rows = statement
        .query_map((tracker.as_str(), int(issue)?), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(sql("cannot read an item's chunks"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql("cannot read an item's chunks"))?;
    let mut chunks = rows
        .into_iter()
        .map(|(stored, ordinal, text)| {
            Ok(StoredChunk {
                part: part(&stored)?,
                ordinal,
                text,
            })
        })
        .collect::<Result<Vec<_>, CorpusError>>()?;
    chunks.sort_by(|a, b| (a.part, a.ordinal).cmp(&(b.part, b.ordinal)));
    Ok(chunks)
}

impl CorpusReader {
    /// The items with a stored `blocked_by` edge to `tracker#number`, by tracker and number.
    pub fn blocking(
        &self,
        tracker: &TrackerKey,
        number: &IssueNumber,
    ) -> Result<Vec<ItemKey>, CorpusError> {
        blocking(self.conn(), tracker, number)
    }

    /// The items of `tracker` whose milestone is `milestone`, deleted rows included, ascending.
    pub fn milestone_items(
        &self,
        tracker: &TrackerKey,
        milestone: &str,
    ) -> Result<Vec<IssueNumber>, CorpusError> {
        milestone_items(self.conn(), tracker, milestone)
    }

    /// Every chunk of `tracker#number`, by part (the item first, then the comments by id, then
    /// the artefacts) and ordinal.
    pub fn item_chunks(
        &self,
        tracker: &TrackerKey,
        number: &IssueNumber,
    ) -> Result<Vec<StoredChunk>, CorpusError> {
        item_chunks(self.conn(), tracker, number)
    }
}
