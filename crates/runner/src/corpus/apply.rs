//! The changes a corpus source gives, design #848 §6.2 and §7, and how the store applies them.
//!
//! Each [`Change`] carries its own sequence number, the plane's or the GitHub source's local
//! one, which must be above `meta.seq`. `apply_in` applies one change inside a transaction the
//! caller opened, with the advance of `meta.seq`, and returns the chunks it removed and added so
//! that further tables can follow them in the same transaction.

use mintswarm_domain::corpus::{Document, DocumentKey, Fields, Part};
use mintswarm_domain::ids::{IssueNumber, TrackerKey};
use rusqlite::{OptionalExtension, Transaction};
use sha2::{Digest, Sha256};

use super::store::{CorpusError, sql};

/// The kind of a link from one item to another; sub-issues and blocking are their reverses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EdgeKind {
    /// The target is the item's parent.
    Parent,
    /// The item is blocked by the target.
    BlockedBy,
}

impl EdgeKind {
    /// The kind's name, as `edges.kind` records it.
    pub const fn as_str(self) -> &'static str {
        match self {
            EdgeKind::Parent => "parent",
            EdgeKind::BlockedBy => "blocked_by",
        }
    }
}

/// A link from an item to another item, which need not be in the corpus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edge {
    /// What the link is.
    pub kind: EdgeKind,
    /// The target's tracker.
    pub target_tracker: TrackerKey,
    /// The target's number.
    pub target_number: IssueNumber,
}

/// An item's own fields and links, as the `items` and `edges` tables hold them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemRecord {
    /// The item's tracker.
    pub tracker_key: TrackerKey,
    /// The item's number.
    pub number: IssueNumber,
    /// The fields every document of the item carries.
    pub fields: Fields,
    /// The item's web URL.
    pub url: String,
    /// Whether the item's author is trusted on its tracker.
    pub author_trusted: bool,
    /// The item's links, which replace those recorded before.
    pub edges: Vec<Edge>,
}

/// A comment document's author and creation time, as `documents.author` and
/// `documents.created_at` hold them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentMeta {
    /// The author's login.
    pub author: String,
    /// When the comment was created, as the tracker gives it.
    pub created_at: String,
}

/// One change to the corpus, with its sequence number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// A document, new or changed: its chunks replace those recorded before. Its item must be
    /// in the corpus.
    Upsert {
        /// The change's sequence number.
        seq: i64,
        /// The document.
        document: Document,
        /// A comment document's author and time; `None` for any other document.
        comment: Option<CommentMeta>,
    },
    /// A deleted document: its chunks go, and its row, and for the item's own document the
    /// item's row, stay marked deleted.
    Tombstone {
        /// The change's sequence number.
        seq: i64,
        /// The document.
        key: DocumentKey,
    },
    /// An item's fields and links.
    Item {
        /// The change's sequence number.
        seq: i64,
        /// The item.
        item: ItemRecord,
    },
}

impl Change {
    /// The change's sequence number.
    pub fn seq(&self) -> i64 {
        match self {
            Change::Upsert { seq, .. }
            | Change::Tombstone { seq, .. }
            | Change::Item { seq, .. } => *seq,
        }
    }
}

/// A chunk a change added.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddedChunk {
    /// The chunk's id, never reused.
    pub chunk_id: i64,
    /// The SHA-256 of the chunk's text, in lowercase hexadecimal.
    pub text_sha256: String,
}

/// What a change did to the chunks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// The ids of the chunks it removed, ascending.
    pub removed: Vec<i64>,
    /// The chunks it added, in their document's order.
    pub added: Vec<AddedChunk>,
}

/// `number` as SQLite stores it, or [`CorpusError::Value`] above `i64::MAX`.
fn int(number: &IssueNumber) -> Result<i64, CorpusError> {
    i64::try_from(number.0).map_err(|_| CorpusError::Value {
        column: "items.number",
        value: number.0.to_string(),
    })
}

/// The SHA-256 of `text`, in lowercase hexadecimal.
fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Apply `change` inside the open transaction `tx`.
///
/// A change whose sequence number is not above `meta.seq` is refused with
/// [`CorpusError::Stale`], and an upsert of an item with no live row, missing or marked deleted,
/// with [`CorpusError::UnknownItem`], both before anything is written. Otherwise `meta.seq` is set
/// first, then the rows change. On an error the caller drops `tx`, which rolls all of it back.
pub(crate) fn apply_in(tx: &Transaction<'_>, change: &Change) -> Result<Applied, CorpusError> {
    let seq = change.seq();
    let applied: i64 = tx
        .query_row("SELECT seq FROM meta WHERE id = 1", [], |row| row.get(0))
        .map_err(sql("cannot read the corpus sequence number"))?;
    if seq <= applied {
        return Err(CorpusError::Stale { seq, applied });
    }
    if let Change::Upsert { document, .. } = change {
        let key = &document.key;
        if !item_live(tx, &key.tracker_key, &key.number)? {
            return Err(CorpusError::UnknownItem {
                tracker_key: key.tracker_key.clone(),
                number: key.number.clone(),
            });
        }
    }
    tx.execute("UPDATE meta SET seq = ?1 WHERE id = 1", [seq])
        .map_err(sql("cannot advance the corpus sequence number"))?;
    match change {
        Change::Upsert {
            seq,
            document,
            comment,
        } => upsert(tx, *seq, document, comment.as_ref()),
        Change::Tombstone { seq, key } => tombstone(tx, *seq, key),
        Change::Item { seq, item } => item_change(tx, *seq, item),
    }
}

/// Whether the item has a row in `items` that is not marked deleted.
fn item_live(
    tx: &Transaction<'_>,
    tracker_key: &TrackerKey,
    number: &IssueNumber,
) -> Result<bool, CorpusError> {
    tx.query_row(
        "SELECT 1 FROM items WHERE tracker_key = ?1 AND number = ?2 AND deleted = 0",
        (tracker_key.as_str(), int(number)?),
        |_| Ok(()),
    )
    .optional()
    .map(|row| row.is_some())
    .map_err(sql("cannot read a corpus item"))
}

/// Delete the chunks of the document `key`, which the triggers drop from `chunks_fts`, and
/// return their ids, ascending.
fn delete_chunks(tx: &Transaction<'_>, key: &DocumentKey) -> Result<Vec<i64>, CorpusError> {
    let part = key.part.to_string();
    let params = (key.tracker_key.as_str(), int(&key.number)?, part.as_str());
    let removed = {
        let mut statement = tx
            .prepare(
                "SELECT chunk_id FROM chunks \
                 WHERE tracker_key = ?1 AND number = ?2 AND part = ?3 ORDER BY chunk_id",
            )
            .map_err(sql("cannot list a document's chunks"))?;
        let rows = statement
            .query_map(params, |row| row.get::<_, i64>(0))
            .map_err(sql("cannot list a document's chunks"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(sql("cannot list a document's chunks"))?
    };
    tx.execute(
        "DELETE FROM chunks WHERE tracker_key = ?1 AND number = ?2 AND part = ?3",
        params,
    )
    .map_err(sql("cannot delete a document's chunks"))?;
    Ok(removed)
}

/// Replace the chunks of `document` and record it as live at `seq`, with `comment`'s author and
/// time, NULL when `None`.
fn upsert(
    tx: &Transaction<'_>,
    seq: i64,
    document: &Document,
    comment: Option<&CommentMeta>,
) -> Result<Applied, CorpusError> {
    let key = &document.key;
    let removed = delete_chunks(tx, key)?;
    let part = key.part.to_string();
    let fields = &document.fields;
    let item_type = fields.item_type.map(|item_type| item_type.as_str());
    let mut added = Vec::new();
    {
        let mut insert = tx
            .prepare(
                "INSERT INTO chunks \
                 (tracker_key, number, part, ordinal, text, text_sha256, type, state, role) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )
            .map_err(sql("cannot insert a chunk"))?;
        for (ordinal, text) in (0_i64..).zip(document.chunks()) {
            let text_sha256 = sha256_hex(&text);
            insert
                .execute((
                    key.tracker_key.as_str(),
                    int(&key.number)?,
                    part.as_str(),
                    ordinal,
                    &text,
                    &text_sha256,
                    item_type,
                    fields.state.as_str(),
                    fields.role.as_str(),
                ))
                .map_err(sql("cannot insert a chunk"))?;
            added.push(AddedChunk {
                chunk_id: tx.last_insert_rowid(),
                text_sha256,
            });
        }
    }
    tx.execute(
        "INSERT INTO documents \
         (tracker_key, number, part, text_sha256, seq, deleted, author, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?7) \
         ON CONFLICT (tracker_key, number, part) DO UPDATE SET \
         text_sha256 = excluded.text_sha256, seq = excluded.seq, deleted = 0, \
         author = excluded.author, created_at = excluded.created_at",
        (
            key.tracker_key.as_str(),
            int(&key.number)?,
            part.as_str(),
            sha256_hex(&document.text),
            seq,
            comment.map(|meta| meta.author.as_str()),
            comment.map(|meta| meta.created_at.as_str()),
        ),
    )
    .map_err(sql("cannot write a document"))?;
    set_item_seq(tx, &key.tracker_key, &key.number, seq, false)?;
    Ok(Applied { removed, added })
}

/// Set an item's `seq`, and mark it deleted when `deleted`.
fn set_item_seq(
    tx: &Transaction<'_>,
    tracker_key: &TrackerKey,
    number: &IssueNumber,
    seq: i64,
    deleted: bool,
) -> Result<(), CorpusError> {
    let statement = if deleted {
        "UPDATE items SET seq = ?3, deleted = 1 WHERE tracker_key = ?1 AND number = ?2"
    } else {
        "UPDATE items SET seq = ?3 WHERE tracker_key = ?1 AND number = ?2"
    };
    tx.execute(statement, (tracker_key.as_str(), int(number)?, seq))
        .map_err(sql("cannot write a corpus item"))?;
    Ok(())
}

/// Delete the document `key`'s chunks and mark it deleted; for the item's own document, mark
/// the item deleted too. A document the corpus does not hold changes nothing.
fn tombstone(tx: &Transaction<'_>, seq: i64, key: &DocumentKey) -> Result<Applied, CorpusError> {
    let removed = delete_chunks(tx, key)?;
    tx.execute(
        "UPDATE documents SET seq = ?4, deleted = 1 \
         WHERE tracker_key = ?1 AND number = ?2 AND part = ?3",
        (
            key.tracker_key.as_str(),
            int(&key.number)?,
            key.part.to_string(),
            seq,
        ),
    )
    .map_err(sql("cannot mark a document deleted"))?;
    if key.part == Part::Item {
        set_item_seq(tx, &key.tracker_key, &key.number, seq, true)?;
    }
    Ok(Applied {
        removed,
        added: Vec::new(),
    })
}

/// Write an item's row, keeping its `first_seq`, replace its edges and rewrite the filter
/// columns of its chunks. The chunks' text is untouched, so `chunks_fts` is too.
fn item_change(tx: &Transaction<'_>, seq: i64, item: &ItemRecord) -> Result<Applied, CorpusError> {
    let fields = &item.fields;
    let item_type = fields.item_type.map(|item_type| item_type.as_str());
    let labels = serde_json::Value::from(fields.labels.clone()).to_string();
    let tracker_key = item.tracker_key.as_str();
    let number = int(&item.number)?;
    tx.execute(
        "INSERT INTO items (tracker_key, number, role, type, state, title, milestone, labels, \
         author_trusted, url, first_seq, seq, deleted) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11, 0) \
         ON CONFLICT (tracker_key, number) DO UPDATE SET \
         role = excluded.role, type = excluded.type, state = excluded.state, \
         title = excluded.title, milestone = excluded.milestone, labels = excluded.labels, \
         author_trusted = excluded.author_trusted, url = excluded.url, seq = excluded.seq, \
         deleted = 0",
        (
            tracker_key,
            number,
            fields.role.as_str(),
            item_type,
            fields.state.as_str(),
            &fields.title,
            fields.milestone.as_deref(),
            &labels,
            item.author_trusted,
            &item.url,
            seq,
        ),
    )
    .map_err(sql("cannot write a corpus item"))?;
    tx.execute(
        "DELETE FROM edges WHERE tracker_key = ?1 AND number = ?2",
        (tracker_key, number),
    )
    .map_err(sql("cannot replace an item's edges"))?;
    {
        let mut insert = tx
            .prepare(
                "INSERT OR IGNORE INTO edges \
                 (tracker_key, number, kind, target_tracker, target_number) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .map_err(sql("cannot replace an item's edges"))?;
        for edge in &item.edges {
            insert
                .execute((
                    tracker_key,
                    number,
                    edge.kind.as_str(),
                    edge.target_tracker.as_str(),
                    int(&edge.target_number)?,
                ))
                .map_err(sql("cannot replace an item's edges"))?;
        }
    }
    tx.execute(
        "UPDATE chunks SET type = ?3, state = ?4, role = ?5 \
         WHERE tracker_key = ?1 AND number = ?2",
        (
            tracker_key,
            number,
            item_type,
            fields.state.as_str(),
            fields.role.as_str(),
        ),
    )
    .map_err(sql("cannot rewrite an item's chunks"))?;
    Ok(Applied::default())
}
