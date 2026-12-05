//! The runner's corpus store: its lock, apply in one transaction, tombstones, the rebuild on
//! another source kind or schema version, the lexical query and the lock-free reader.

#![cfg(test)]

use std::path::Path;

use mintswarm_domain::corpus::{Document, DocumentKey, Fields, ItemState, ItemType, Marks, Part};
use mintswarm_domain::ids::{IssueNumber, TrackerKey};
use mintswarm_domain::project::TrackerRole;
use mintswarm_runner::corpus::apply::{Change, Edge, EdgeKind, ItemRecord};
use mintswarm_runner::corpus::lexical::{Filters, LEXICAL_TOP, StateFilter, match_expression};
use mintswarm_runner::corpus::store::{CorpusError, CorpusReader, CorpusWriter, SourceKind};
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

/// A read-write connection beside the writer.
fn raw(dir: &Path) -> Connection {
    Connection::open(dir.join("corpus.sqlite")).unwrap()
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

/// A fresh corpus directory with a GitHub writer.
fn writer() -> (TempDir, CorpusWriter) {
    let tmp = TempDir::new().unwrap();
    let writer = CorpusWriter::open(tmp.path(), SourceKind::GitHub).unwrap();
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
                expected: 1
            }
        ),
        "{err:?}"
    );
    let writer = CorpusWriter::open(tmp.path(), SourceKind::GitHub).unwrap();
    assert_empty(tmp.path(), &writer, "github");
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
