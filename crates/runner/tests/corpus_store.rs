//! The runner's corpus store: its lock, apply in one transaction, tombstones, the rebuild on
//! another source kind or schema version, the lexical query and the lock-free reader; the chunk
//! vectors, the embeddings cache, the model change and the fused search; `meta.trackers`, the
//! authors cache, the rebuild on request and the stored-state reads a source compares against.

#![cfg(test)]

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use mintswarm_domain::corpus::{Document, DocumentKey, Fields, ItemState, ItemType, Marks, Part};
use mintswarm_domain::ids::{IssueNumber, TrackerKey};
use mintswarm_domain::project::TrackerRole;
use mintswarm_runner::corpus::apply::{Applied, Change, CommentMeta, Edge, EdgeKind, ItemRecord};
use mintswarm_runner::corpus::embed::{EmbedError, Embedder, ModelId, normalise};
use mintswarm_runner::corpus::lexical::{
    Filters, LEXICAL_TOP, LexicalHit, StateFilter, match_expression,
};
use mintswarm_runner::corpus::search::SearchHit;
use mintswarm_runner::corpus::source::StoredView;
use mintswarm_runner::corpus::store::{
    CorpusError, CorpusReader, CorpusWriter, SCHEMA_VERSION, SourceKind, stored_source,
};
use mintswarm_runner::corpus::stored::{AuthorRow, sha256_hex, sort_edges};
use mintswarm_runner::corpus::trackers::SyncedTracker;
use mintswarm_runner::corpus::vectors::{self, DIMS};
use rusqlite::Connection;
use tempfile::TempDir;

/// The tracker most tests use.
const TRACKER: &str = "main";

fn tracker(key: &str) -> TrackerKey {
    TrackerKey::new(key).unwrap()
}

fn fields(title: &str, item_type: Option<ItemType>, state: ItemState) -> Fields {
    Fields {
        title: title.to_owned(),
        item_type,
        state,
        labels: vec!["corpus".to_owned()],
        milestone: None,
        role: TrackerRole::Tracking,
    }
}

/// The item change of `key#number`.
fn item(seq: i64, key: &str, number: u64, fields: Fields) -> Change {
    Change::Item {
        seq,
        item: ItemRecord {
            tracker_key: tracker(key),
            number: IssueNumber(number),
            fields,
            url: format!("https://example.test/{key}/{number}"),
            author_trusted: true,
            edges: vec![Edge {
                kind: EdgeKind::Parent,
                target_tracker: tracker(key),
                target_number: IssueNumber(1000),
            }],
        },
    }
}

/// The upsert of `key#number`'s document `part`, with `text` as its text.
fn upsert(seq: i64, key: &str, number: u64, part: Part, fields: Fields, text: &str) -> Change {
    Change::Upsert {
        seq,
        document: Document {
            key: DocumentKey {
                tracker_key: tracker(key),
                number: IssueNumber(number),
                part,
            },
            text: text.to_owned(),
            fields,
            marks: Marks::default(),
        },
        comment: None,
    }
}

/// The item document of `key#number`: its title and, when `body` is not empty, its body.
fn upsert_item(seq: i64, key: &str, number: u64, fields: Fields, body: &str) -> Change {
    let text = if body.is_empty() {
        fields.title.clone()
    } else {
        format!("{}\n\n{body}", fields.title)
    };
    upsert(seq, key, number, Part::Item, fields, &text)
}

fn tombstone(seq: i64, key: &str, number: u64, part: Part) -> Change {
    Change::Tombstone {
        seq,
        key: DocumentKey {
            tracker_key: tracker(key),
            number: IssueNumber(number),
            part,
        },
    }
}

/// A deterministic embedder: each word of a text adds ±1 at a place its hash under the model's
/// name picks, plus a small model-seeded constant, normalised. It records the texts it embeds and
/// can be set to fail on one call of `embed_documents`.
#[derive(Debug)]
struct FakeEmbedder {
    model: ModelId,
    /// Every text passed to `embed_documents`, in order.
    embedded: Vec<String>,
    /// The `embed_documents` calls made.
    calls: usize,
    /// The 1-based `embed_documents` call that fails.
    fail_on: Option<usize>,
}

impl FakeEmbedder {
    fn new(name: &str) -> FakeEmbedder {
        FakeEmbedder {
            model: ModelId {
                name: name.to_owned(),
                sha256: "00".to_owned(),
            },
            embedded: Vec::new(),
            calls: 0,
            fail_on: None,
        }
    }

    /// The vector of `text` under this model.
    fn vector(&self, text: &str) -> Vec<f32> {
        let place = |word: &str| {
            let mut hasher = DefaultHasher::new();
            (self.model.name.as_str(), word).hash(&mut hasher);
            hasher.finish()
        };
        let mut vector = vec![0.0_f32; DIMS];
        vector[(place("") % DIMS as u64) as usize] += 0.01;
        for word in text.split_whitespace() {
            let hash = place(&word.to_lowercase());
            let sign = if hash & 1 == 0 { 1.0 } else { -1.0 };
            vector[((hash >> 1) % DIMS as u64) as usize] += sign;
        }
        normalise(vector).unwrap()
    }

    /// `vector(text)` as vec0 stores it.
    fn bytes(&self, text: &str) -> Vec<u8> {
        self.vector(text)
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }
}

impl Embedder for FakeEmbedder {
    fn model(&self) -> &ModelId {
        &self.model
    }

    fn dims(&self) -> usize {
        DIMS
    }

    fn embed_documents(&mut self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.calls += 1;
        if self.fail_on == Some(self.calls) {
            return Err(EmbedError::Backend("injected".to_owned()));
        }
        self.embedded
            .extend(texts.iter().map(|text| (*text).to_owned()));
        Ok(texts.iter().map(|text| self.vector(text)).collect())
    }

    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, EmbedError> {
        Ok(self.vector(text))
    }
}

/// The corpus writer of a test with its embedder; every apply is followed by the check that
/// chunks and vectors match one to one, whether the apply succeeded or not.
#[derive(Debug)]
struct Writer {
    writer: CorpusWriter,
    embedder: FakeEmbedder,
    dir: PathBuf,
}

impl Writer {
    fn apply(&mut self, change: &Change) -> Result<Applied, CorpusError> {
        let result = self.writer.apply(change, &mut self.embedder);
        assert_vectors_match_chunks(&self.dir);
        result
    }

    fn seq(&self) -> Result<i64, CorpusError> {
        self.writer.seq()
    }

    fn lexical(&self, query: &str, filters: &Filters) -> Result<Vec<LexicalHit>, CorpusError> {
        self.writer.lexical(query, filters)
    }

    fn search(
        &mut self,
        query: &str,
        filters: &Filters,
        limit: Option<usize>,
    ) -> Result<Vec<SearchHit>, CorpusError> {
        self.writer
            .search(query, filters, limit, &mut self.embedder)
    }
}

/// A read-write connection beside the writer, with sqlite-vec registered.
fn raw(dir: &Path) -> Connection {
    vectors::register().unwrap();
    Connection::open(dir.join("corpus.sqlite")).unwrap()
}

/// The ids `query` returns on a raw connection, ascending.
fn ids(dir: &Path, query: &str) -> Vec<i64> {
    let conn = raw(dir);
    let mut statement = conn.prepare(query).unwrap();
    let mut ids: Vec<i64> = statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    ids.sort();
    ids
}

/// Check that every chunk has a vector row and every vector row a chunk.
fn assert_vectors_match_chunks(dir: &Path) {
    assert_eq!(
        ids(dir, "SELECT chunk_id FROM chunks"),
        ids(dir, "SELECT chunk_id FROM chunk_vectors")
    );
}

/// The one integer `query` returns on a raw connection.
fn count(dir: &Path, query: &str) -> i64 {
    raw(dir).query_row(query, [], |row| row.get(0)).unwrap()
}

/// How many chunks the FTS index matches for `term`.
fn fts_matches(dir: &Path, term: &str) -> i64 {
    raw(dir)
        .query_row(
            "SELECT count(*) FROM chunks_fts WHERE chunks_fts MATCH ?1",
            [term],
            |row| row.get(0),
        )
        .unwrap()
}

/// Check the FTS5 index against its content table.
fn integrity_check(dir: &Path) {
    raw(dir)
        .execute(
            "INSERT INTO chunks_fts (chunks_fts, rank) VALUES ('integrity-check', 1)",
            [],
        )
        .unwrap();
}

/// A fresh corpus directory with a GitHub writer and an embedder of model `a`.
fn writer() -> (TempDir, Writer) {
    let tmp = TempDir::new().unwrap();
    let writer = Writer {
        writer: CorpusWriter::open(tmp.path(), SourceKind::GitHub).unwrap(),
        embedder: FakeEmbedder::new("a"),
        dir: tmp.path().to_owned(),
    };
    (tmp, writer)
}

fn open_fields(title: &str) -> Fields {
    fields(title, Some(ItemType::Implementation), ItemState::Open)
}

#[test]
fn upsert_replaces_chunks_and_fts_rows_and_advances_seq() {
    let (tmp, mut writer) = writer();
    let dir = tmp.path();
    writer
        .apply(&item(1, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    let first = writer
        .apply(&upsert_item(2, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap();
    assert_eq!(first.removed, Vec::<i64>::new());
    assert_eq!(first.added.len(), 2);
    assert_eq!(writer.seq().unwrap(), 2);
    assert_eq!(fts_matches(dir, "apples"), 1);

    let second = writer
        .apply(&upsert_item(3, TRACKER, 7, open_fields("Seven"), "pears"))
        .unwrap();
    let mut first_ids: Vec<i64> = first.added.iter().map(|chunk| chunk.chunk_id).collect();
    first_ids.sort();
    assert_eq!(second.removed, first_ids);
    assert!(
        second
            .added
            .iter()
            .all(|chunk| !first_ids.contains(&chunk.chunk_id))
    );
    assert_eq!(writer.seq().unwrap(), 3);
    assert_eq!(fts_matches(dir, "apples"), 0);
    assert_eq!(fts_matches(dir, "pears"), 1);
    assert_eq!(count(dir, "SELECT count(*) FROM chunks"), 2);
    assert_eq!(
        count(dir, "SELECT seq FROM documents WHERE part = 'item'"),
        3
    );
    assert_eq!(count(dir, "SELECT seq FROM items"), 3);
    integrity_check(dir);
}

#[test]
fn failed_upsert_leaves_seq_and_rows() {
    let (tmp, mut writer) = writer();
    let dir = tmp.path();
    writer
        .apply(&item(1, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    writer
        .apply(&upsert_item(2, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap();
    raw(dir)
        .execute_batch(
            "CREATE TRIGGER fail_second BEFORE INSERT ON chunks WHEN new.ordinal = 1 BEGIN \
             SELECT RAISE(ABORT, 'injected'); END;",
        )
        .unwrap();
    let err = writer
        .apply(&upsert_item(3, TRACKER, 7, open_fields("Seven"), "pears"))
        .unwrap_err();
    assert!(matches!(err, CorpusError::Sqlite { .. }), "{err:?}");
    assert_eq!(writer.seq().unwrap(), 2);
    assert_eq!(fts_matches(dir, "apples"), 1);
    assert_eq!(fts_matches(dir, "pears"), 0);
    assert_eq!(count(dir, "SELECT count(*) FROM chunks"), 2);
    assert_eq!(count(dir, "SELECT seq FROM documents"), 2);
    integrity_check(dir);
}

#[test]
fn tombstone_removes_chunks_and_fts_rows_and_keeps_the_item_deleted() {
    let (tmp, mut writer) = writer();
    let dir = tmp.path();
    writer
        .apply(&item(1, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    let added = writer
        .apply(&upsert_item(2, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap()
        .added;
    let applied = writer.apply(&tombstone(3, TRACKER, 7, Part::Item)).unwrap();
    let mut ids: Vec<i64> = added.iter().map(|chunk| chunk.chunk_id).collect();
    ids.sort();
    assert_eq!(applied.removed, ids);
    assert_eq!(writer.seq().unwrap(), 3);
    assert_eq!(count(dir, "SELECT count(*) FROM chunks"), 0);
    assert_eq!(fts_matches(dir, "apples"), 0);
    assert_eq!(fts_matches(dir, "Seven"), 0);
    assert_eq!(count(dir, "SELECT deleted FROM items WHERE number = 7"), 1);
    assert_eq!(count(dir, "SELECT seq FROM items WHERE number = 7"), 3);
    assert_eq!(count(dir, "SELECT deleted FROM documents"), 1);
    // A tombstone of a document the corpus never held only advances the sequence number.
    writer
        .apply(&tombstone(4, TRACKER, 99, Part::Item))
        .unwrap();
    assert_eq!(writer.seq().unwrap(), 4);
    assert_eq!(count(dir, "SELECT count(*) FROM items"), 1);
    integrity_check(dir);
}

#[test]
fn comment_tombstone_leaves_the_item() {
    let (tmp, mut writer) = writer();
    let dir = tmp.path();
    writer
        .apply(&item(1, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    writer
        .apply(&upsert_item(2, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap();
    writer
        .apply(&upsert(
            3,
            TRACKER,
            7,
            Part::Comment(42),
            open_fields("Seven"),
            "bananas",
        ))
        .unwrap();
    assert_eq!(fts_matches(dir, "bananas"), 1);
    writer
        .apply(&tombstone(4, TRACKER, 7, Part::Comment(42)))
        .unwrap();
    assert_eq!(fts_matches(dir, "bananas"), 0);
    assert_eq!(fts_matches(dir, "apples"), 1);
    assert_eq!(count(dir, "SELECT deleted FROM items"), 0);
    assert_eq!(
        count(
            dir,
            "SELECT deleted FROM documents WHERE part = 'comment:42'"
        ),
        1
    );
    integrity_check(dir);
}

#[test]
fn item_change_keeps_first_seq_and_rewrites_filter_columns() {
    let (tmp, mut writer) = writer();
    let dir = tmp.path();
    writer
        .apply(&item(1, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    writer
        .apply(&upsert_item(2, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap();
    let closed = fields("Seven", Some(ItemType::Plan), ItemState::Closed);
    let applied = writer.apply(&item(3, TRACKER, 7, closed)).unwrap();
    assert!(applied.removed.is_empty() && applied.added.is_empty());
    assert_eq!(count(dir, "SELECT first_seq FROM items"), 1);
    assert_eq!(count(dir, "SELECT seq FROM items"), 3);
    assert_eq!(
        count(
            dir,
            "SELECT count(*) FROM chunks WHERE state = 'closed' AND type = 'plan'"
        ),
        2
    );
    assert_eq!(count(dir, "SELECT count(*) FROM chunks"), 2);
    assert_eq!(
        count(
            dir,
            "SELECT count(*) FROM edges WHERE kind = 'parent' AND target_number = 1000"
        ),
        1
    );
    assert_eq!(fts_matches(dir, "apples"), 1);
    integrity_check(dir);
}

#[test]
fn stale_seq_is_refused() {
    let (tmp, mut writer) = writer();
    writer
        .apply(&item(5, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    for seq in [5, 4] {
        let err = writer
            .apply(&item(seq, TRACKER, 8, open_fields("Eight")))
            .unwrap_err();
        assert!(
            matches!(err, CorpusError::Stale { seq: s, applied: 5 } if s == seq),
            "{err:?}"
        );
    }
    assert_eq!(writer.seq().unwrap(), 5);
    assert_eq!(count(tmp.path(), "SELECT count(*) FROM items"), 1);
}

#[test]
fn upsert_of_unknown_item_is_refused() {
    let (tmp, mut writer) = writer();
    let err = writer
        .apply(&upsert_item(1, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap_err();
    assert!(
        matches!(&err, CorpusError::UnknownItem { number, .. } if number.0 == 7),
        "{err:?}"
    );
    assert_eq!(writer.seq().unwrap(), 0);
    assert_eq!(count(tmp.path(), "SELECT count(*) FROM chunks"), 0);
    assert_eq!(count(tmp.path(), "SELECT count(*) FROM documents"), 0);
}

#[test]
fn upsert_of_deleted_item_is_refused() {
    let (tmp, mut writer) = writer();
    let dir = tmp.path();
    writer
        .apply(&item(1, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    writer
        .apply(&upsert_item(2, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap();
    writer.apply(&tombstone(3, TRACKER, 7, Part::Item)).unwrap();
    let err = writer
        .apply(&upsert(
            4,
            TRACKER,
            7,
            Part::Comment(42),
            open_fields("Seven"),
            "bananas",
        ))
        .unwrap_err();
    assert!(
        matches!(&err, CorpusError::UnknownItem { number, .. } if number.0 == 7),
        "{err:?}"
    );
    assert_eq!(writer.seq().unwrap(), 3);
    assert_eq!(count(dir, "SELECT count(*) FROM chunks"), 0);
    assert_eq!(fts_matches(dir, "bananas"), 0);
    assert_eq!(count(dir, "SELECT deleted FROM items WHERE number = 7"), 1);
    // An item change brings the item back, and its documents are taken again.
    writer
        .apply(&item(4, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    writer
        .apply(&upsert(
            5,
            TRACKER,
            7,
            Part::Comment(42),
            open_fields("Seven"),
            "bananas",
        ))
        .unwrap();
    assert_eq!(fts_matches(dir, "bananas"), 1);
    integrity_check(dir);
}

/// A corpus directory whose GitHub writer applied an item with one document, then closed.
fn filled() -> TempDir {
    let (tmp, mut writer) = writer();
    writer
        .apply(&item(1, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    writer
        .apply(&upsert_item(2, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap();
    tmp
}

/// Check that the corpus in `dir` is empty, from `source`, at sequence number 0.
fn assert_empty(dir: &Path, writer: &CorpusWriter, source: &str) {
    assert_vectors_match_chunks(dir);
    assert_eq!(count(dir, "SELECT count(*) FROM embeddings"), 0);
    assert_eq!(
        count(dir, "SELECT count(*) FROM meta WHERE model IS NULL"),
        1
    );
    assert_eq!(writer.seq().unwrap(), 0);
    for table in ["items", "edges", "documents", "chunks", "authors"] {
        assert_eq!(
            count(dir, &format!("SELECT count(*) FROM {table}")),
            0,
            "{table}"
        );
    }
    assert_eq!(fts_matches(dir, "apples"), 0);
    let found: String = raw(dir)
        .query_row("SELECT source FROM meta", [], |row| row.get(0))
        .unwrap();
    assert_eq!(found, source);
    integrity_check(dir);
}

#[test]
fn other_source_kind_rebuilds_empty() {
    let tmp = filled();
    let writer = CorpusWriter::open(tmp.path(), SourceKind::Plane).unwrap();
    assert_empty(tmp.path(), &writer, "plane");
}

#[test]
fn same_source_kind_keeps_rows() {
    let tmp = filled();
    let writer = CorpusWriter::open(tmp.path(), SourceKind::GitHub).unwrap();
    assert_eq!(writer.seq().unwrap(), 2);
    assert_eq!(count(tmp.path(), "SELECT count(*) FROM chunks"), 2);
    assert_eq!(fts_matches(tmp.path(), "apples"), 1);
    integrity_check(tmp.path());
}

#[test]
fn other_schema_version_rebuilds_empty() {
    let tmp = filled();
    raw(tmp.path())
        .execute("UPDATE meta SET schema_version = 0", [])
        .unwrap();
    let err = CorpusReader::open(tmp.path()).unwrap_err();
    assert!(
        matches!(
            err,
            CorpusError::SchemaMismatch {
                found: 0,
                expected: SCHEMA_VERSION
            }
        ),
        "{err:?}"
    );
    let writer = CorpusWriter::open(tmp.path(), SourceKind::GitHub).unwrap();
    assert_empty(tmp.path(), &writer, "github");
}

#[test]
fn a_schema_version_2_file_rebuilds_empty() {
    let tmp = filled();
    raw(tmp.path())
        .execute("UPDATE meta SET schema_version = 2", [])
        .unwrap();
    assert!(matches!(
        CorpusReader::open(tmp.path()),
        Err(CorpusError::SchemaMismatch { found: 2, .. })
    ));
    let writer = CorpusWriter::open(tmp.path(), SourceKind::GitHub).unwrap();
    assert_empty(tmp.path(), &writer, "github");
}

#[test]
fn an_upsert_stores_a_comment_author_and_time() {
    let (tmp, mut writer) = writer();
    writer
        .apply(&item(1, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    writer
        .apply(&upsert_item(2, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap();
    let comment = match upsert(
        3,
        TRACKER,
        7,
        Part::Comment(5),
        open_fields("Seven"),
        "pears",
    ) {
        Change::Upsert { seq, document, .. } => Change::Upsert {
            seq,
            document,
            comment: Some(CommentMeta {
                author: "Maintainer".to_owned(),
                created_at: "2026-12-02T10:00:00Z".to_owned(),
            }),
        },
        _ => unreachable!(),
    };
    writer.apply(&comment).unwrap();
    let meta = |part: &str| -> (Option<String>, Option<String>) {
        raw(tmp.path())
            .query_row(
                "SELECT author, created_at FROM documents WHERE part = ?1",
                [part],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
    };
    assert_eq!(
        meta("comment:5"),
        (
            Some("Maintainer".to_owned()),
            Some("2026-12-02T10:00:00Z".to_owned())
        )
    );
    assert_eq!(meta("item"), (None, None));

    // a later upsert without the meta clears it, as it replaces the whole row
    writer
        .apply(&upsert(
            4,
            TRACKER,
            7,
            Part::Comment(5),
            open_fields("Seven"),
            "plums",
        ))
        .unwrap();
    assert_eq!(meta("comment:5"), (None, None));
}

#[test]
fn lexical_returns_at_most_fifty_in_bm25_order() {
    let (tmp, mut writer) = writer();
    let mut seq = 0;
    let mut next = || {
        seq += 1;
        seq
    };
    for number in 1..=60 {
        let title = format!("Item {number}");
        writer
            .apply(&item(next(), TRACKER, number, open_fields(&title)))
            .unwrap();
        writer
            .apply(&upsert_item(
                next(),
                TRACKER,
                number,
                open_fields(&title),
                "widget",
            ))
            .unwrap();
    }
    writer
        .apply(&item(next(), TRACKER, 61, open_fields("Item 61")))
        .unwrap();
    writer
        .apply(&upsert_item(
            next(),
            TRACKER,
            61,
            open_fields("Item 61"),
            "widget widget widget",
        ))
        .unwrap();
    let hits = writer.lexical("widget", &Filters::default()).unwrap();
    assert_eq!(hits.len(), LEXICAL_TOP);
    assert_eq!(hits[0].number, IssueNumber(61));
    assert!(hits.windows(2).all(|pair| pair[0].score <= pair[1].score));
    integrity_check(tmp.path());
}

#[test]
fn lexical_applies_state_type_and_tracker_filters() {
    let (tmp, mut writer) = writer();
    let items = [
        (TRACKER, 1, Some(ItemType::Implementation), ItemState::Open),
        (TRACKER, 2, Some(ItemType::Plan), ItemState::Closed),
        (TRACKER, 3, Some(ItemType::PullRequest), ItemState::Merged),
        ("other", 4, Some(ItemType::Design), ItemState::Open),
        (TRACKER, 5, None, ItemState::Open),
    ];
    let mut seq = 0;
    for (key, number, item_type, state) in items {
        let fields = fields(&format!("Item {number}"), item_type, state);
        seq += 1;
        writer
            .apply(&item(seq, key, number, fields.clone()))
            .unwrap();
        seq += 1;
        writer
            .apply(&upsert_item(seq, key, number, fields, "needle"))
            .unwrap();
    }
    let numbers = |filters: Filters| -> Vec<u64> {
        let mut numbers: Vec<u64> = writer
            .lexical("needle", &filters)
            .unwrap()
            .iter()
            .map(|hit| hit.number.0)
            .collect();
        numbers.sort();
        numbers
    };
    assert_eq!(numbers(Filters::default()), [1, 2, 3, 4, 5]);
    let state = |state| Filters {
        state,
        ..Filters::default()
    };
    assert_eq!(numbers(state(StateFilter::Open)), [1, 4, 5]);
    assert_eq!(numbers(state(StateFilter::Closed)), [2, 3]);
    assert_eq!(
        numbers(Filters {
            types: vec![ItemType::Plan, ItemType::PullRequest],
            ..Filters::default()
        }),
        [2, 3]
    );
    assert_eq!(
        numbers(Filters {
            tracker: Some(tracker("other")),
            ..Filters::default()
        }),
        [4]
    );
    assert_eq!(
        numbers(Filters {
            state: StateFilter::Open,
            types: vec![ItemType::Implementation, ItemType::Design],
            tracker: Some(tracker(TRACKER)),
        }),
        [1]
    );
    integrity_check(tmp.path());
}

#[test]
fn lexical_quotes_terms() {
    let (tmp, mut writer) = writer();
    writer
        .apply(&item(1, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    writer
        .apply(&upsert_item(2, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap();
    assert_eq!(
        match_expression(r#"say "hi""#).as_deref(),
        Some(r#""say" OR """hi""""#)
    );
    assert_eq!(match_expression(" \t\n"), None);
    for query in [
        r#"apples""#,
        "-apples",
        "apples OR",
        "NEAR(apples",
        "apples*",
        "* - OR",
    ] {
        writer.lexical(query, &Filters::default()).unwrap();
    }
    assert_eq!(
        writer
            .lexical("pears apples", &Filters::default())
            .unwrap()
            .len(),
        1
    );
    assert!(writer.lexical("", &Filters::default()).unwrap().is_empty());
    integrity_check(tmp.path());
}

#[test]
fn reader_sees_last_commit_while_writer_holds_lock() {
    let (tmp, mut writer) = writer();
    let dir = tmp.path();
    writer
        .apply(&item(1, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    let reader = CorpusReader::open(dir).unwrap();
    assert_eq!(reader.seq().unwrap(), 1);
    writer
        .apply(&upsert_item(2, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap();
    assert_eq!(reader.seq().unwrap(), 2);
    assert_eq!(
        reader.lexical("apples", &Filters::default()).unwrap().len(),
        1
    );

    let mut pending = raw(dir);
    let tx = pending.transaction().unwrap();
    tx.execute("UPDATE meta SET seq = 99", []).unwrap();
    assert_eq!(reader.seq().unwrap(), 2);
    tx.rollback().unwrap();

    writer.apply(&tombstone(3, TRACKER, 7, Part::Item)).unwrap();
    assert_eq!(reader.seq().unwrap(), 3);
    assert!(
        reader
            .lexical("apples", &Filters::default())
            .unwrap()
            .is_empty()
    );
    integrity_check(dir);
}

#[test]
fn reader_opens_after_the_writer_closed() {
    let tmp = filled();
    let reader = CorpusReader::open(tmp.path()).unwrap();
    assert_eq!(reader.seq().unwrap(), 2);
    assert_eq!(
        reader.lexical("apples", &Filters::default()).unwrap().len(),
        1
    );
}

#[test]
fn second_writer_is_refused() {
    let (tmp, _writer) = writer();
    let err = CorpusWriter::open(tmp.path(), SourceKind::GitHub).unwrap_err();
    assert!(matches!(err, CorpusError::Locked { .. }), "{err:?}");
    // The runner store's lock is a different file, never taken by the corpus.
    assert!(!tmp.path().join("lock").exists());
}

#[test]
fn reader_without_a_file_is_missing() {
    let tmp = TempDir::new().unwrap();
    let err = CorpusReader::open(tmp.path()).unwrap_err();
    assert!(matches!(err, CorpusError::Missing { .. }), "{err:?}");
    assert!(!tmp.path().join("corpus.sqlite").exists());
}

/// The vector vec0 holds for `chunk_id`, as bytes.
fn stored_vector(dir: &Path, chunk_id: i64) -> Vec<u8> {
    raw(dir)
        .query_row(
            "SELECT embedding FROM chunk_vectors WHERE chunk_id = ?1",
            [chunk_id],
            |row| row.get(0),
        )
        .unwrap()
}

/// Every chunk's id and text, by id.
fn chunk_texts(dir: &Path) -> Vec<(i64, String)> {
    let conn = raw(dir);
    let mut statement = conn
        .prepare("SELECT chunk_id, text FROM chunks ORDER BY chunk_id")
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// Check that every chunk's vector is `embedder`'s vector of its text.
fn assert_vectors_of(dir: &Path, embedder: &FakeEmbedder) {
    for (chunk_id, text) in chunk_texts(dir) {
        assert_eq!(
            stored_vector(dir, chunk_id),
            embedder.bytes(&text),
            "{text}"
        );
    }
}

/// `meta.model`.
fn model(dir: &Path) -> Option<String> {
    raw(dir)
        .query_row("SELECT model FROM meta", [], |row| row.get(0))
        .unwrap()
}

/// The ids of `applied`'s added chunks, ascending.
fn added_ids(applied: &Applied) -> Vec<i64> {
    let mut ids: Vec<i64> = applied.added.iter().map(|chunk| chunk.chunk_id).collect();
    ids.sort();
    ids
}

/// The numbers of `hits`, ascending.
fn hit_numbers(hits: &[SearchHit]) -> Vec<u64> {
    let mut numbers: Vec<u64> = hits.iter().map(|hit| hit.number.0).collect();
    numbers.sort();
    numbers
}

/// An item body of `sections` sections, each with its own heading and word.
fn long_body(sections: usize) -> String {
    (0..sections)
        .map(|index| format!("## Section {index}\n\nword{index}"))
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[test]
fn upsert_replaces_vectors_with_chunks() {
    let (tmp, mut writer) = writer();
    let dir = tmp.path();
    writer
        .apply(&item(1, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    let first = writer
        .apply(&upsert_item(2, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap();
    assert_eq!(
        ids(dir, "SELECT chunk_id FROM chunk_vectors"),
        added_ids(&first)
    );
    assert_vectors_of(dir, &writer.embedder);
    assert_eq!(model(dir).as_deref(), Some("a@sha256:00"));

    let second = writer
        .apply(&upsert_item(3, TRACKER, 7, open_fields("Seven"), "pears"))
        .unwrap();
    let vectors = ids(dir, "SELECT chunk_id FROM chunk_vectors");
    assert_eq!(vectors, added_ids(&second));
    assert!(
        first
            .added
            .iter()
            .all(|chunk| !vectors.contains(&chunk.chunk_id))
    );
    assert_vectors_of(dir, &writer.embedder);
    integrity_check(dir);
}

#[test]
fn failed_upsert_keeps_old_vectors() {
    let (tmp, mut writer) = writer();
    let dir = tmp.path();
    writer
        .apply(&item(1, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    let first = writer
        .apply(&upsert_item(2, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap();
    writer.embedder.fail_on = Some(writer.embedder.calls + 1);
    let err = writer
        .apply(&upsert_item(3, TRACKER, 7, open_fields("Seven"), "pears"))
        .unwrap_err();
    assert!(matches!(err, CorpusError::Embed { .. }), "{err:?}");
    assert_eq!(writer.seq().unwrap(), 2);
    assert_eq!(
        ids(dir, "SELECT chunk_id FROM chunk_vectors"),
        added_ids(&first)
    );
    assert_vectors_of(dir, &writer.embedder);
    assert_eq!(fts_matches(dir, "apples"), 1);
    assert_eq!(fts_matches(dir, "pears"), 0);
    assert_eq!(count(dir, "SELECT count(*) FROM embeddings"), 2);
    integrity_check(dir);
}

#[test]
fn tombstone_removes_vectors() {
    let (tmp, mut writer) = writer();
    let dir = tmp.path();
    writer
        .apply(&item(1, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    let item_document = writer
        .apply(&upsert_item(2, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap();
    writer
        .apply(&upsert(
            3,
            TRACKER,
            7,
            Part::Comment(42),
            open_fields("Seven"),
            "bananas",
        ))
        .unwrap();
    assert_eq!(count(dir, "SELECT count(*) FROM chunk_vectors"), 3);
    writer
        .apply(&tombstone(4, TRACKER, 7, Part::Comment(42)))
        .unwrap();
    assert_eq!(
        ids(dir, "SELECT chunk_id FROM chunk_vectors"),
        added_ids(&item_document)
    );
    writer.apply(&tombstone(5, TRACKER, 7, Part::Item)).unwrap();
    assert_eq!(count(dir, "SELECT count(*) FROM chunk_vectors"), 0);
    // The cache keeps what was embedded.
    assert_eq!(count(dir, "SELECT count(*) FROM embeddings"), 3);
}

#[test]
fn item_change_rewrites_vector_metadata() {
    let (tmp, mut writer) = writer();
    let dir = tmp.path();
    writer
        .apply(&item(1, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    writer
        .apply(&upsert_item(2, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap();
    let embedded = writer.embedder.embedded.len();
    writer
        .apply(&item(
            3,
            TRACKER,
            7,
            fields("Seven", None, ItemState::Closed),
        ))
        .unwrap();
    assert_eq!(
        count(
            dir,
            "SELECT count(*) FROM chunk_vectors \
             WHERE type = '' AND state = 'closed' AND role = 'tracking' \
             AND tracker_key = 'main' AND number = 7"
        ),
        2
    );
    writer
        .apply(&item(
            4,
            TRACKER,
            7,
            fields("Seven", Some(ItemType::Plan), ItemState::Merged),
        ))
        .unwrap();
    assert_eq!(
        count(
            dir,
            "SELECT count(*) FROM chunk_vectors WHERE type = 'plan' AND state = 'merged'"
        ),
        2
    );
    assert_eq!(writer.embedder.embedded.len(), embedded);
    assert_vectors_of(dir, &writer.embedder);
}

#[test]
fn unchanged_text_is_not_embedded_again() {
    let (tmp, mut writer) = writer();
    let dir = tmp.path();
    writer
        .apply(&item(1, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    writer
        .apply(&upsert_item(2, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap();
    assert_eq!(writer.embedder.embedded, ["#7 Seven", "#7 Seven\n\napples"]);

    // The same document again.
    writer
        .apply(&upsert_item(3, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap();
    // The same text in another document.
    writer
        .apply(&upsert(
            4,
            TRACKER,
            7,
            Part::Comment(42),
            open_fields("Seven"),
            "apples",
        ))
        .unwrap();
    assert_eq!(writer.embedder.embedded.len(), 2);
    assert_eq!(writer.embedder.calls, 1);

    // One text twice in one document: two chunks, embedded once.
    let paragraph = "word ".repeat(200);
    let applied = writer
        .apply(&upsert(
            5,
            TRACKER,
            7,
            Part::Comment(43),
            open_fields("Seven"),
            &format!("{paragraph}\n\n{paragraph}"),
        ))
        .unwrap();
    assert_eq!(applied.added.len(), 2);
    assert_eq!(applied.added[0].text_sha256, applied.added[1].text_sha256);
    assert_eq!(writer.embedder.embedded.len(), 3);
    assert_vectors_of(dir, &writer.embedder);

    // Another model embeds every text once; back to the first model, the cache serves all.
    writer.embedder = FakeEmbedder::new("b");
    writer
        .apply(&item(6, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    assert_eq!(writer.embedder.embedded.len(), 3);
    assert_vectors_of(dir, &writer.embedder);
    writer.embedder = FakeEmbedder::new("a");
    writer
        .apply(&item(7, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    assert_eq!(writer.embedder.calls, 0);
    assert_eq!(model(dir).as_deref(), Some("a@sha256:00"));
    assert_vectors_of(dir, &writer.embedder);
}

#[test]
fn failed_apply_leaves_no_chunk_without_vector() {
    let (tmp, mut writer) = writer();
    let dir = tmp.path();
    writer
        .apply(&item(1, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    // 71 distinct chunks: two embedder calls, the second fails.
    writer.embedder.fail_on = Some(2);
    let err = writer
        .apply(&upsert_item(
            2,
            TRACKER,
            7,
            open_fields("Seven"),
            &long_body(70),
        ))
        .unwrap_err();
    assert!(matches!(err, CorpusError::Embed { .. }), "{err:?}");
    assert_eq!(writer.seq().unwrap(), 1);
    assert_eq!(count(dir, "SELECT count(*) FROM chunks"), 0);
    assert_eq!(count(dir, "SELECT count(*) FROM embeddings"), 0);

    writer.embedder.fail_on = None;
    let applied = writer
        .apply(&upsert_item(
            3,
            TRACKER,
            7,
            open_fields("Seven"),
            &long_body(70),
        ))
        .unwrap();
    assert_eq!(applied.added.len(), 71);
    assert_eq!(count(dir, "SELECT count(*) FROM chunk_vectors"), 71);

    // A model change whose re-embed fails on its second call.
    let mut other = FakeEmbedder::new("b");
    other.fail_on = Some(2);
    writer.embedder = other;
    let err = writer
        .apply(&item(4, TRACKER, 7, open_fields("Seven")))
        .unwrap_err();
    assert!(matches!(err, CorpusError::Embed { .. }), "{err:?}");
    assert_eq!(writer.seq().unwrap(), 3);
    assert_eq!(count(dir, "SELECT count(*) FROM chunk_vectors"), 71);
    integrity_check(dir);
}

#[test]
fn model_change_reembeds_on_next_write() {
    let (tmp, mut writer) = writer();
    let dir = tmp.path();
    writer
        .apply(&item(1, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    writer
        .apply(&upsert_item(2, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap();
    let reader = CorpusReader::open(dir).unwrap();
    let mut first = FakeEmbedder::new("a");
    let mut second = FakeEmbedder::new("b");
    let found = reader
        .search("apples", &Filters::default(), None, &mut first)
        .unwrap();
    assert_eq!(hit_numbers(&found), [7]);
    let err = reader
        .search("apples", &Filters::default(), None, &mut second)
        .unwrap_err();
    assert!(matches!(err, CorpusError::ModelMismatch { .. }), "{err:?}");

    writer.embedder = FakeEmbedder::new("b");
    let err = writer
        .search("apples", &Filters::default(), None)
        .unwrap_err();
    assert!(matches!(err, CorpusError::ModelMismatch { .. }), "{err:?}");
    writer
        .apply(&item(3, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    assert_eq!(writer.embedder.embedded, ["#7 Seven", "#7 Seven\n\napples"]);
    assert_eq!(model(dir).as_deref(), Some("b@sha256:00"));
    assert_vectors_of(dir, &writer.embedder);
    assert_eq!(count(dir, "SELECT count(*) FROM embeddings"), 4);

    let found = reader
        .search("apples", &Filters::default(), None, &mut second)
        .unwrap();
    assert_eq!(hit_numbers(&found), [7]);
    let err = reader
        .search("apples", &Filters::default(), None, &mut first)
        .unwrap_err();
    assert!(matches!(err, CorpusError::ModelMismatch { .. }), "{err:?}");
}

#[test]
fn failed_reembed_keeps_old_model() {
    let (tmp, mut writer) = writer();
    let dir = tmp.path();
    writer
        .apply(&item(1, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    writer
        .apply(&upsert_item(2, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap();
    let mut other = FakeEmbedder::new("b");
    other.fail_on = Some(1);
    writer.embedder = other;
    let err = writer
        .apply(&item(3, TRACKER, 7, open_fields("Seven")))
        .unwrap_err();
    assert!(matches!(err, CorpusError::Embed { .. }), "{err:?}");
    assert_eq!(writer.seq().unwrap(), 2);
    assert_eq!(model(dir).as_deref(), Some("a@sha256:00"));
    assert_vectors_of(dir, &FakeEmbedder::new("a"));
    assert_eq!(count(dir, "SELECT count(*) FROM embeddings"), 2);
    let reader = CorpusReader::open(dir).unwrap();
    let err = reader
        .search(
            "apples",
            &Filters::default(),
            None,
            &mut FakeEmbedder::new("b"),
        )
        .unwrap_err();
    assert!(matches!(err, CorpusError::ModelMismatch { .. }), "{err:?}");
    assert_eq!(
        reader
            .search(
                "apples",
                &Filters::default(),
                None,
                &mut FakeEmbedder::new("a")
            )
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn search_before_any_write_or_without_terms_finds_nothing() {
    let (tmp, mut writer) = writer();
    assert_eq!(model(tmp.path()), None);
    assert!(
        writer
            .search("apples", &Filters::default(), None)
            .unwrap()
            .is_empty()
    );
    writer
        .apply(&item(1, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    writer
        .apply(&upsert_item(2, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap();
    assert!(
        writer
            .search(" \t", &Filters::default(), None)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn search_filters_both_queries() {
    let (_tmp, mut writer) = writer();
    let items = [
        (TRACKER, 1, Some(ItemType::Implementation), ItemState::Open),
        (TRACKER, 2, Some(ItemType::Plan), ItemState::Closed),
        (TRACKER, 3, Some(ItemType::PullRequest), ItemState::Merged),
        ("other", 4, Some(ItemType::Design), ItemState::Open),
        (TRACKER, 5, None, ItemState::Open),
    ];
    let mut seq = 0;
    for (key, number, item_type, state) in items {
        let fields = fields(&format!("Item {number}"), item_type, state);
        seq += 1;
        writer
            .apply(&item(seq, key, number, fields.clone()))
            .unwrap();
        seq += 1;
        writer
            .apply(&upsert_item(seq, key, number, fields, "needle"))
            .unwrap();
    }
    // `zebra` matches no chunk lexically, so its results come from the vector query alone.
    assert!(
        writer
            .lexical("zebra", &Filters::default())
            .unwrap()
            .is_empty()
    );
    let state = |state| Filters {
        state,
        ..Filters::default()
    };
    let cases: [(Filters, &[u64]); 6] = [
        (Filters::default(), &[1, 2, 3, 4, 5]),
        (state(StateFilter::Open), &[1, 4, 5]),
        (state(StateFilter::Closed), &[2, 3]),
        (
            Filters {
                types: vec![ItemType::Plan, ItemType::PullRequest],
                ..Filters::default()
            },
            &[2, 3],
        ),
        (
            Filters {
                tracker: Some(tracker("other")),
                ..Filters::default()
            },
            &[4],
        ),
        (
            Filters {
                state: StateFilter::Open,
                types: vec![ItemType::Implementation, ItemType::Design],
                tracker: Some(tracker(TRACKER)),
            },
            &[1],
        ),
    ];
    for (filters, expected) in cases {
        for query in ["needle", "zebra"] {
            let hits = writer.search(query, &filters, Some(50)).unwrap();
            assert_eq!(hit_numbers(&hits), expected, "{query} {filters:?}");
        }
    }
}

#[test]
fn search_filters_follow_item_changes() {
    let (_tmp, mut writer) = writer();
    writer
        .apply(&item(1, TRACKER, 7, open_fields("Seven")))
        .unwrap();
    writer
        .apply(&upsert_item(2, TRACKER, 7, open_fields("Seven"), "apples"))
        .unwrap();
    let open = Filters {
        state: StateFilter::Open,
        ..Filters::default()
    };
    let plans = Filters {
        types: vec![ItemType::Plan],
        ..Filters::default()
    };
    for query in ["apples", "zebra"] {
        assert_eq!(
            hit_numbers(&writer.search(query, &open, None).unwrap()),
            [7]
        );
        assert!(writer.search(query, &plans, None).unwrap().is_empty());
    }
    writer
        .apply(&item(
            3,
            TRACKER,
            7,
            fields("Seven", Some(ItemType::Plan), ItemState::Closed),
        ))
        .unwrap();
    for query in ["apples", "zebra"] {
        assert!(writer.search(query, &open, None).unwrap().is_empty());
        assert_eq!(
            hit_numbers(&writer.search(query, &plans, None).unwrap()),
            [7]
        );
    }
}

#[test]
fn search_caps_the_limit_at_fifty() {
    let (_tmp, mut writer) = writer();
    let mut seq = 0;
    for number in 1..=60 {
        let title = format!("Item {number}");
        seq += 1;
        writer
            .apply(&item(seq, TRACKER, number, open_fields(&title)))
            .unwrap();
        seq += 1;
        writer
            .apply(&upsert_item(seq, TRACKER, number, open_fields(&title), ""))
            .unwrap();
    }
    assert_eq!(count(&writer.dir, "SELECT count(*) FROM chunks"), 60);
    let hits = writer
        .search("Item", &Filters::default(), Some(100))
        .unwrap();
    assert_eq!(hits.len(), 50);
    assert!(hits.windows(2).all(|pair| {
        pair[0].score > pair[1].score
            || (pair[0].score == pair[1].score
                && (&pair[0].tracker_key, &pair[0].number)
                    < (&pair[1].tracker_key, &pair[1].number))
    }));
    assert_eq!(
        writer
            .search("Item", &Filters::default(), None)
            .unwrap()
            .len(),
        10
    );
}

#[test]
fn wrong_length_query_vector_is_the_search_query_error() {
    let (tmp, _writer) = writer();
    let err = vectors::semantic(&raw(tmp.path()), &[0.0; 3], &Filters::default()).unwrap_err();
    match err {
        CorpusError::Embed { context, source } => {
            assert_eq!(context, "cannot embed the search query");
            assert!(
                matches!(
                    source,
                    EmbedError::WrongDimension {
                        expected: DIMS,
                        actual: 3
                    }
                ),
                "{source:?}"
            );
        }
        other => panic!("{other:?}"),
    }
}

// --- meta.trackers, the authors cache and the stored-state reads --------------------------------

fn synced(key: &str, since: Option<&str>) -> SyncedTracker {
    SyncedTracker {
        tracker_key: tracker(key),
        locator: "acme/widgets".to_owned(),
        role: TrackerRole::Tracking,
        since: since.map(str::to_owned),
    }
}

fn author(login: &str, trusted: bool) -> AuthorRow {
    AuthorRow {
        login: login.to_owned(),
        trusted,
        read_at: "2001-01-01T00:00:00Z".to_owned(),
    }
}

#[test]
fn trackers_round_trip_through_finish_pass_without_touching_seq() {
    let tmp = filled();
    let mut writer = CorpusWriter::open(tmp.path(), SourceKind::GitHub).unwrap();
    assert!(writer.trackers().unwrap().is_empty(), "NULL is no trackers");
    let trackers = vec![
        synced(TRACKER, Some("2001-01-01T00:00:00Z")),
        synced("other", None),
    ];
    writer
        .finish_pass(
            &trackers,
            &[
                (tracker(TRACKER), author("carol", true)),
                (tracker(TRACKER), author("dave", false)),
            ],
            None,
        )
        .unwrap();
    assert_eq!(writer.seq().unwrap(), 2);
    assert_eq!(writer.trackers().unwrap(), trackers);
    let reader = CorpusReader::open(tmp.path()).unwrap();
    assert_eq!(reader.trackers().unwrap(), trackers);
    assert_eq!(
        StoredView::authors(&reader, &tracker(TRACKER)).unwrap(),
        [author("carol", true), author("dave", false)]
    );
    assert!(
        StoredView::authors(&reader, &tracker("other"))
            .unwrap()
            .is_empty()
    );
    drop(reader);
    writer
        .finish_pass(&trackers, &[(tracker(TRACKER), author("dave", true))], None)
        .unwrap();
    assert_eq!(
        StoredView::authors(&writer, &tracker(TRACKER)).unwrap(),
        [author("carol", true), author("dave", true)]
    );
}

#[test]
fn finish_pass_records_full_pass_at_and_a_later_none_keeps_it() {
    let tmp = filled();
    let mut writer = CorpusWriter::open(tmp.path(), SourceKind::GitHub).unwrap();
    assert_eq!(writer.full_pass_at().unwrap(), None);
    let trackers = vec![synced(TRACKER, Some("2001-01-01T00:00:00Z"))];
    writer
        .finish_pass(&trackers, &[], Some("2001-01-01T00:00:00Z"))
        .unwrap();
    assert_eq!(
        writer.full_pass_at().unwrap().as_deref(),
        Some("2001-01-01T00:00:00Z")
    );
    assert_eq!(writer.seq().unwrap(), 2);
    writer.finish_pass(&trackers, &[], None).unwrap();
    assert_eq!(writer.seq().unwrap(), 2);
    let reader = CorpusReader::open(tmp.path()).unwrap();
    assert_eq!(
        StoredView::full_pass_at(&reader).unwrap().as_deref(),
        Some("2001-01-01T00:00:00Z")
    );
    assert_eq!(
        StoredView::full_pass_at(&writer).unwrap().as_deref(),
        Some("2001-01-01T00:00:00Z")
    );
}

#[test]
fn live_documents_leave_out_tombstones_in_tracker_number_and_part_order() {
    let (tmp, mut writer) = writer();
    let changes = [
        item(1, "other", 3, open_fields("Three")),
        upsert_item(2, "other", 3, open_fields("Three"), ""),
        item(3, TRACKER, 9, open_fields("Nine")),
        upsert(
            4,
            TRACKER,
            9,
            Part::Comment(20),
            open_fields("Nine"),
            "late",
        ),
        upsert(
            5,
            TRACKER,
            9,
            Part::Comment(7),
            open_fields("Nine"),
            "early",
        ),
        upsert_item(6, TRACKER, 9, open_fields("Nine"), ""),
        item(7, TRACKER, 7, open_fields("Seven")),
        upsert_item(8, TRACKER, 7, open_fields("Seven"), ""),
        upsert(
            9,
            TRACKER,
            7,
            Part::Comment(1),
            open_fields("Seven"),
            "gone",
        ),
        tombstone(10, TRACKER, 7, Part::Comment(1)),
    ];
    for change in &changes {
        writer.apply(change).unwrap();
    }
    let key = |tracker_key: &str, number: u64, part: Part| DocumentKey {
        tracker_key: tracker(tracker_key),
        number: IssueNumber(number),
        part,
    };
    let expected = [
        key(TRACKER, 7, Part::Item),
        key(TRACKER, 9, Part::Item),
        key(TRACKER, 9, Part::Comment(7)),
        key(TRACKER, 9, Part::Comment(20)),
        key("other", 3, Part::Item),
    ];
    assert_eq!(
        StoredView::live_documents(&writer.writer).unwrap(),
        expected
    );
    let reader = CorpusReader::open(tmp.path()).unwrap();
    assert_eq!(StoredView::live_documents(&reader).unwrap(), expected);
}

#[test]
fn a_malformed_trackers_value_is_refused() {
    let tmp = filled();
    for value in [
        "{}",
        "[{\"tracker_key\": \"main\"}]",
        "[{\"tracker_key\": \"main\", \"locator\": \"a/b\", \"role\": \"boss\", \"since\": null}]",
    ] {
        raw(tmp.path())
            .execute("UPDATE meta SET trackers = ?1", [value])
            .unwrap();
        let err = CorpusReader::open(tmp.path())
            .unwrap()
            .trackers()
            .unwrap_err();
        assert!(
            matches!(
                err,
                CorpusError::Value {
                    column: "meta.trackers",
                    ..
                }
            ),
            "{value}: {err:?}"
        );
    }
}

#[test]
fn open_rebuilt_empties_the_corpus() {
    let tmp = filled();
    let writer = CorpusWriter::open_rebuilt(tmp.path(), SourceKind::GitHub).unwrap();
    assert_empty(tmp.path(), &writer, "github");
}

#[test]
fn stored_source_reads_meta_whatever_the_version() {
    let tmp = TempDir::new().unwrap();
    assert_eq!(stored_source(tmp.path()).unwrap(), None);
    drop(CorpusWriter::open(tmp.path(), SourceKind::Plane).unwrap());
    raw(tmp.path())
        .execute("UPDATE meta SET schema_version = 0", [])
        .unwrap();
    assert_eq!(stored_source(tmp.path()).unwrap().as_deref(), Some("plane"));
    let empty = TempDir::new().unwrap();
    std::fs::write(empty.path().join("corpus.sqlite"), b"").unwrap();
    assert_eq!(stored_source(empty.path()).unwrap(), None);
}

#[test]
fn stored_reads_give_back_what_apply_wrote() {
    let (tmp, mut writer) = writer();
    let mut record = match item(1, TRACKER, 7, open_fields("Seven")) {
        Change::Item { item, .. } => item,
        _ => unreachable!(),
    };
    record.fields.labels = vec!["z".to_owned(), "a".to_owned()];
    record.fields.milestone = Some("M1".to_owned());
    record.edges.push(Edge {
        kind: EdgeKind::BlockedBy,
        target_tracker: tracker(TRACKER),
        target_number: IssueNumber(3),
    });
    sort_edges(&mut record.edges);
    writer
        .apply(&Change::Item {
            seq: 1,
            item: record.clone(),
        })
        .unwrap();
    let document = match upsert_item(2, TRACKER, 7, record.fields.clone(), "apples") {
        Change::Upsert { document, .. } => document,
        _ => unreachable!(),
    };
    writer
        .apply(&Change::Upsert {
            seq: 2,
            document: document.clone(),
            comment: None,
        })
        .unwrap();
    writer
        .apply(&tombstone(3, TRACKER, 7, Part::Comment(5)))
        .unwrap();
    drop(writer);

    let reader = CorpusReader::open(tmp.path()).unwrap();
    let stored = StoredView::item(&reader, &tracker(TRACKER), &IssueNumber(7))
        .unwrap()
        .unwrap();
    assert_eq!(stored.record, record);
    assert!(!stored.deleted);
    assert_eq!(
        StoredView::item(&reader, &tracker(TRACKER), &IssueNumber(8)).unwrap(),
        None
    );
    let held = StoredView::document(&reader, &document.key)
        .unwrap()
        .unwrap();
    assert_eq!(held.text_sha256, sha256_hex(&document.text));
    assert_eq!(
        held.chunk_sha256,
        document
            .chunks()
            .iter()
            .map(|chunk| sha256_hex(chunk))
            .collect::<Vec<_>>()
    );
    assert!(!held.deleted);
    let comment = DocumentKey {
        part: Part::Comment(5),
        ..document.key.clone()
    };
    assert_eq!(StoredView::document(&reader, &comment).unwrap(), None);
    assert_eq!(
        StoredView::children(&reader, &tracker(TRACKER), &IssueNumber(1000)).unwrap(),
        [IssueNumber(7)]
    );
    assert!(
        StoredView::children(&reader, &tracker(TRACKER), &IssueNumber(3))
            .unwrap()
            .is_empty()
    );
}
