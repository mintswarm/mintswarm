//! The work-item DAG specification: the cases every [`ItemDag`] passes, whatever its backend.
//!
//! Each case is a `pub async fn` that takes a factory making an empty store, whose database
//! holds a project [`PROJECT`], and panics when the store breaks the contract. Every backend's
//! test file runs every case, one test each. The read cases read through both entry points, a
//! locked transaction and the lock-free reads, and require them to agree:
//!
//! - [`item_reads_fields_and_edges`]
//! - [`item_reads_a_stub`]
//! - [`item_of_an_absent_key_is_none`]
//! - [`open_blockers_counts_open_and_unknown_plus_unread`]
//! - [`lock_free_reads_see_committed_state_only`]
//! - [`full_row_write_creates_stubs_for_absent_targets`]
//! - [`stub_no_edge_points_at_is_deleted`]
//! - [`demoted_row_pointed_at_becomes_a_stub`]
//! - [`demoted_row_nobody_points_at_is_deleted`]
//! - [`stale_row_version_conflicts_and_leaves_the_row`]
//! - [`insert_of_a_taken_key_conflicts`]
//! - [`update_of_a_missing_row_is_not_found`]
//! - [`conflict_leaves_the_transaction_usable`]
//! - [`dropped_transaction_leaves_nothing`]
//! - [`malformed_writes_are_invalid`]

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;

use mintswarm_domain::ids::{IssueNumber, ProjectId};
use mintswarm_domain::item_dag::{
    Blocker, Depth, Edge, EdgeKind, ItemKey, ItemProvenance, ItemRow, ItemState, RowWrite, Surface,
};
use mintswarm_domain::tracker::{IssueType, Login};

use crate::item_dag::{
    Bookkeeping, ItemDag, ItemWrite, LockedItems, Mark, StoredItem, TrackedItems,
    TrackedItemsError, Written,
};
use crate::store::RowVersion;

/// The project every case writes in; a Postgres database must hold it in `projects`.
pub const PROJECT: &str = "p";

/// The project's repository.
const REPO: &str = "o/r";

/// Another repository, for stubs outside the project's own.
const OTHER: &str = "o/other";

/// The key of `issue` in the project's repository.
pub fn key(issue: u64) -> ItemKey {
    key_in(REPO, issue)
}

/// The key of `issue` in `repository`.
fn key_in(repository: &str, issue: u64) -> ItemKey {
    ItemKey::new(
        ProjectId(PROJECT.to_owned()),
        repository,
        IssueNumber(issue),
    )
}

/// A full, trusted, admissible Implementation row of `key`, open, with two labels.
pub fn full_row(key: ItemKey) -> ItemRow {
    ItemRow {
        key,
        depth: Depth::Full,
        state: ItemState::Open,
        kind: Some(IssueType::Implementation),
        labels: vec!["a".to_owned(), "mintswarm".to_owned()],
        provenance: Some(ItemProvenance {
            author: Login("zmij".to_owned()),
            author_is_bot: false,
            surface: Surface::Tracker,
            owner: Some(Login("zmij".to_owned())),
        }),
        unread_blockers: 0,
        admissible: true,
        admitted: false,
    }
}

/// The stub row of `key` in `state`.
fn stub(key: ItemKey, state: ItemState) -> ItemRow {
    ItemRow {
        key,
        depth: Depth::Stub,
        state,
        kind: None,
        labels: Vec::new(),
        provenance: None,
        unread_blockers: 0,
        admissible: false,
        admitted: false,
    }
}

fn edge(kind: EdgeKind, to: ItemKey) -> Edge {
    Edge { kind, to }
}

fn blocked_by(to: ItemKey) -> Edge {
    edge(EdgeKind::BlockedBy, to)
}

fn insert(row: ItemRow, edges: impl IntoIterator<Item = Edge>) -> ItemWrite {
    ItemWrite::new(row.key.clone(), RowWrite::Insert(row), None)
        .with_edges(edges.into_iter().collect())
}

async fn begin<D: ItemDag>(dag: &D) -> D::Locked {
    dag.begin().await.expect("begin")
}

/// Applies `writes` in one locked transaction and commits it.
async fn seed<D: ItemDag>(dag: &D, writes: impl IntoIterator<Item = ItemWrite>) -> Vec<Written> {
    let mut tx = begin(dag).await;
    let mut written = Vec::new();
    for write in writes {
        written.push(tx.write(write).await.expect("a seed write"));
    }
    tx.commit().await.expect("commit of a seed");
    written
}

/// The row of `key`, read in a locked transaction and without the lock, which must agree.
async fn read<D: ItemDag>(dag: &D, key: &ItemKey) -> Option<StoredItem> {
    let mut tx = begin(dag).await;
    let locked = tx.item(key).await.expect("a locked read");
    tx.rollback().await.expect("rollback of a read");
    let free = dag.item(key).await.expect("a lock-free read");
    assert_eq!(locked, free, "the two reads of {key:?} disagree");
    free
}

/// `open_blockers` of `key`, read in a locked transaction and without the lock, which must
/// agree.
async fn open_blockers<D: ItemDag>(dag: &D, key: &ItemKey) -> Option<u64> {
    let mut tx = begin(dag).await;
    let locked = tx.open_blockers(key).await.expect("a locked read");
    tx.rollback().await.expect("rollback of a read");
    let free = dag.open_blockers(key).await.expect("a lock-free read");
    assert_eq!(locked, free, "the two counts of {key:?} disagree");
    free
}

/// The committed row of `key`, which must exist.
async fn stored<D: ItemDag>(dag: &D, key: &ItemKey) -> StoredItem {
    dag.item(key)
        .await
        .expect("a lock-free read")
        .unwrap_or_else(|| panic!("no row for {key:?}"))
}

/// Panics unless `result` is the error `matches` accepts.
fn assert_error<T: std::fmt::Debug>(
    result: Result<T, TrackedItemsError>,
    what: &str,
    matches: impl FnOnce(&TrackedItemsError) -> bool,
) {
    match result {
        Err(error) if matches(&error) => {}
        other => panic!("expected {what}, got {other:?}"),
    }
}

fn is_conflict(error: &TrackedItemsError) -> bool {
    matches!(error, TrackedItemsError::Conflict)
}

fn is_not_found(error: &TrackedItemsError) -> bool {
    matches!(error, TrackedItemsError::NotFound)
}

fn is_invalid(error: &TrackedItemsError) -> bool {
    matches!(error, TrackedItemsError::Invalid(_))
}

/// `item` gives the row's fields and bookkeeping, its parent, its blockers sorted by key with
/// each one's state and depth, its children from incoming `parent` edges and the rows it
/// blocks from incoming `blocked_by` edges.
pub async fn item_reads_fields_and_edges<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let mut row = full_row(key(1));
    row.unread_blockers = 3;
    row.admitted = true;
    let mut main = insert(
        row.clone(),
        [
            edge(EdgeKind::Parent, key(2)),
            blocked_by(key(3)),
            blocked_by(key_in(OTHER, 4)),
            blocked_by(key(7)),
        ],
    );
    main.stub_states = BTreeMap::from([(key(3), ItemState::Closed)]);
    main.bookkeeping = Bookkeeping {
        judged_with: Some("abc123".to_owned()),
        inadmissible_since: Mark::Now,
    };
    seed(
        &dag,
        [
            insert(full_row(key(7)), []),
            main,
            insert(full_row(key(5)), [edge(EdgeKind::Parent, key(1))]),
            insert(full_row(key(6)), [blocked_by(key(1))]),
        ],
    )
    .await;

    let item = read(&dag, &key(1)).await.expect("the row is read");
    assert_eq!(item.item.row, row);
    assert_eq!(item.item.parent, Some(key(2)));
    assert_eq!(
        item.item.blockers,
        vec![
            Blocker {
                key: key_in(OTHER, 4),
                state: ItemState::Unknown,
                depth: Depth::Stub,
            },
            Blocker {
                key: key(3),
                state: ItemState::Closed,
                depth: Depth::Stub,
            },
            Blocker {
                key: key(7),
                state: ItemState::Open,
                depth: Depth::Full,
            },
        ]
    );
    assert_eq!(item.item.children, BTreeSet::from([key(5)]));
    assert_eq!(item.item.blocking, BTreeSet::from([key(6)]));
    assert_eq!(item.version, RowVersion::FIRST);
    assert_eq!(item.judged_with.as_deref(), Some("abc123"));
    assert_eq!(item.inadmissible_since, Some(item.reconciled_at));
    let parent = read(&dag, &key(2)).await.expect("the parent stub is read");
    assert_eq!(parent.item.children, BTreeSet::from([key(1)]));
}

/// `item` reads a stub: its state and version, no edges of its own, and the rows pointing at
/// it.
pub async fn item_reads_a_stub<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let mut write = insert(full_row(key(1)), [blocked_by(key(2))]);
    write.stub_states = BTreeMap::from([(key(2), ItemState::Open)]);
    seed(&dag, [write]).await;
    let item = read(&dag, &key(2)).await.expect("the stub is read");
    assert_eq!(item.item.row, stub(key(2), ItemState::Open));
    assert_eq!(item.item.parent, None);
    assert!(item.item.blockers.is_empty());
    assert!(item.item.children.is_empty());
    assert_eq!(item.item.blocking, BTreeSet::from([key(1)]));
    assert_eq!(item.version, RowVersion::FIRST);
    assert_eq!(item.judged_with, None);
    assert_eq!(item.inadmissible_since, None);
}

/// A key with no row reads as `None`, by `item` and by `open_blockers`.
pub async fn item_of_an_absent_key_is_none<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(&dag, [insert(full_row(key(1)), [])]).await;
    assert_eq!(read(&dag, &key(2)).await, None);
    assert_eq!(open_blockers(&dag, &key(2)).await, None);
}

/// `open_blockers` counts the `open` and `unknown` blockers and adds `unread_blockers`;
/// `closed` and `gone` blockers do not count.
pub async fn open_blockers_counts_open_and_unknown_plus_unread<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let mut row = full_row(key(1));
    row.unread_blockers = 2;
    let states = [
        ItemState::Open,
        ItemState::Closed,
        ItemState::Gone,
        ItemState::Unknown,
    ];
    let mut write = insert(row, (2..6).map(|issue| blocked_by(key(issue))));
    write.stub_states = (2..6).map(key).zip(states).collect();
    seed(&dag, [write, insert(full_row(key(9)), [])]).await;
    assert_eq!(open_blockers(&dag, &key(1)).await, Some(4));
    assert_eq!(open_blockers(&dag, &key(9)).await, Some(0));
    assert_eq!(open_blockers(&dag, &key(10)).await, None);
}

/// A lock-free read sees the last committed state, never an open transaction's writes.
pub async fn lock_free_reads_see_committed_state_only<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let mut tx = begin(&dag).await;
    tx.write(insert(full_row(key(1)), [blocked_by(key(2))]))
        .await
        .expect("an insert");
    assert!(tx.item(&key(1)).await.expect("a read").is_some());
    assert_eq!(dag.item(&key(1)).await.expect("a lock-free read"), None);
    assert_eq!(
        dag.open_blockers(&key(1)).await.expect("a lock-free read"),
        None
    );
    tx.commit().await.expect("commit");
    assert_eq!(
        dag.open_blockers(&key(1)).await.expect("a lock-free read"),
        Some(1)
    );
    assert!(dag.item(&key(2)).await.expect("a lock-free read").is_some());
}

/// A full row whose edges point at absent issues creates a stub for each, in the same and in
/// another repository, in the state the write gives or `unknown`, and leaves an existing row as
/// it is.
pub async fn full_row_write_creates_stubs_for_absent_targets<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(&dag, [insert(full_row(key(9)), [])]).await;
    let before = stored(&dag, &key(9)).await;
    let mut write = insert(
        full_row(key(1)),
        [
            blocked_by(key(2)),
            blocked_by(key_in(OTHER, 3)),
            edge(EdgeKind::Parent, key(9)),
        ],
    );
    write.stub_states = BTreeMap::from([(key(2), ItemState::Closed)]);
    let written = seed(&dag, [write]).await.remove(0);
    assert_eq!(written.version, Some(RowVersion::FIRST));
    assert_eq!(written.created, BTreeSet::from([key(2), key_in(OTHER, 3)]));
    assert!(written.deleted.is_empty());
    assert_eq!(
        stored(&dag, &key(2)).await.item.row,
        stub(key(2), ItemState::Closed)
    );
    let other = stored(&dag, &key_in(OTHER, 3)).await;
    assert_eq!(other.item.row, stub(key_in(OTHER, 3), ItemState::Unknown));
    assert_eq!(other.version, RowVersion::FIRST);
    let after = stored(&dag, &key(9)).await;
    assert_eq!(after.item.row, before.item.row);
    assert_eq!(after.version, before.version);
    assert_eq!(after.item.children, BTreeSet::from([key(1)]));
}

/// Replacing a row's edges deletes, in the same transaction, every stub no edge points at any
/// more, and raises the row's version.
pub async fn stub_no_edge_points_at_is_deleted<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(
        &dag,
        [
            insert(full_row(key(1)), [blocked_by(key(2)), blocked_by(key(3))]),
            insert(full_row(key(4)), [blocked_by(key(3))]),
        ],
    )
    .await;
    let mut tx = begin(&dag).await;
    let written = tx
        .write(
            ItemWrite::new(key(1), RowWrite::Unchanged, Some(RowVersion::FIRST))
                .with_edges(BTreeSet::new()),
        )
        .await
        .expect("an edge write");
    assert_eq!(written.version, Some(RowVersion(2)));
    assert_eq!(written.deleted, BTreeSet::from([key(2)]));
    assert_eq!(tx.item(&key(2)).await.expect("a read"), None);
    let kept = tx.item(&key(3)).await.expect("a read").expect("a stub");
    assert_eq!(kept.item.blocking, BTreeSet::from([key(4)]));
    assert!(dag.item(&key(2)).await.expect("a lock-free read").is_some());
    tx.commit().await.expect("commit");
    assert_eq!(read(&dag, &key(2)).await, None);
    let row = stored(&dag, &key(1)).await;
    assert_eq!(row.version, RowVersion(2));
    assert!(row.item.blockers.is_empty());
}

/// A demoted full row that an edge points at becomes a stub in the given state: its edges go,
/// with the stubs only it pointed at, and its fields and bookkeeping are cleared.
pub async fn demoted_row_pointed_at_becomes_a_stub<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let mut main = insert(full_row(key(1)), [blocked_by(key(3))]);
    main.bookkeeping = Bookkeeping {
        judged_with: Some("abc123".to_owned()),
        inadmissible_since: Mark::Now,
    };
    seed(&dag, [main, insert(full_row(key(2)), [blocked_by(key(1))])]).await;
    let written = seed(
        &dag,
        [ItemWrite::new(
            key(1),
            RowWrite::Demote {
                state: ItemState::Closed,
            },
            Some(RowVersion::FIRST),
        )],
    )
    .await
    .remove(0);
    assert_eq!(written.version, Some(RowVersion(2)));
    assert_eq!(written.deleted, BTreeSet::from([key(3)]));
    let item = read(&dag, &key(1)).await.expect("the stub is read");
    assert_eq!(item.item.row, stub(key(1), ItemState::Closed));
    assert_eq!(item.version, RowVersion(2));
    assert_eq!(item.judged_with, None);
    assert_eq!(item.inadmissible_since, None);
    assert!(item.item.blockers.is_empty());
    assert_eq!(item.item.blocking, BTreeSet::from([key(2)]));
    assert_eq!(read(&dag, &key(3)).await, None);
}

/// A demoted full row that no edge points at is deleted, with the stubs only it pointed at.
pub async fn demoted_row_nobody_points_at_is_deleted<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(
        &dag,
        [
            insert(
                full_row(key(1)),
                [
                    blocked_by(key(2)),
                    blocked_by(key(3)),
                    edge(EdgeKind::Parent, key(4)),
                ],
            ),
            insert(full_row(key(5)), [blocked_by(key(3))]),
        ],
    )
    .await;
    let written = seed(
        &dag,
        [ItemWrite::new(
            key(1),
            RowWrite::Demote {
                state: ItemState::Open,
            },
            Some(RowVersion::FIRST),
        )],
    )
    .await
    .remove(0);
    assert_eq!(written.version, None);
    assert_eq!(written.deleted, BTreeSet::from([key(1), key(2), key(4)]));
    assert!(written.created.is_empty());
    for gone in [1, 2, 4] {
        assert_eq!(read(&dag, &key(gone)).await, None);
    }
    let kept = read(&dag, &key(3)).await.expect("a stub still pointed at");
    assert_eq!(kept.item.blocking, BTreeSet::from([key(5)]));
}

/// A write at a stale version gets a conflict and leaves the row as it was.
pub async fn stale_row_version_conflicts_and_leaves_the_row<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let mut updated = full_row(key(1));
    updated.labels = vec!["b".to_owned()];
    seed(
        &dag,
        [
            insert(full_row(key(1)), [blocked_by(key(2))]),
            ItemWrite::new(
                key(1),
                RowWrite::Update(updated.clone()),
                Some(RowVersion::FIRST),
            ),
        ],
    )
    .await;
    let before = stored(&dag, &key(1)).await;
    assert_eq!(before.version, RowVersion(2));
    let mut stale_row = full_row(key(1));
    stale_row.state = ItemState::Closed;
    let stale = [
        ItemWrite::new(key(1), RowWrite::Update(stale_row), Some(RowVersion::FIRST)),
        ItemWrite::new(key(1), RowWrite::Unchanged, Some(RowVersion::FIRST))
            .with_edges(BTreeSet::new()),
        ItemWrite::new(
            key(1),
            RowWrite::Demote {
                state: ItemState::Closed,
            },
            Some(RowVersion::FIRST),
        ),
    ];
    for write in stale {
        let mut tx = begin(&dag).await;
        assert_error(tx.write(write).await, "a conflict", is_conflict);
        tx.commit().await.expect("commit after a conflict");
    }
    assert_eq!(stored(&dag, &key(1)).await, before);
    assert_eq!(before.item.row, updated);
}

/// An insert of a key that has a row, full or stub, gets a conflict.
pub async fn insert_of_a_taken_key_conflicts<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(&dag, [insert(full_row(key(1)), [blocked_by(key(2))])]).await;
    for taken in [1, 2] {
        let mut tx = begin(&dag).await;
        assert_error(
            tx.write(insert(full_row(key(taken)), [])).await,
            "a conflict",
            is_conflict,
        );
        tx.rollback().await.expect("rollback");
    }
    assert_eq!(
        stored(&dag, &key(2)).await.item.row,
        stub(key(2), ItemState::Unknown)
    );
}

/// A write of a stored row to a key that has none gets `NotFound`, never a conflict.
pub async fn update_of_a_missing_row_is_not_found<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let missing = [
        ItemWrite::new(
            key(1),
            RowWrite::Update(full_row(key(1))),
            Some(RowVersion::FIRST),
        ),
        ItemWrite::new(
            key(1),
            RowWrite::Demote {
                state: ItemState::Closed,
            },
            Some(RowVersion::FIRST),
        ),
        ItemWrite::new(key(1), RowWrite::Unchanged, Some(RowVersion::FIRST))
            .with_edges(BTreeSet::new()),
    ];
    let mut tx = begin(&dag).await;
    for write in missing {
        assert_error(tx.write(write).await, "not found", is_not_found);
    }
    tx.commit().await.expect("commit");
    assert_eq!(read(&dag, &key(1)).await, None);
}

/// After a conflict, the transaction goes on: its later writes commit.
pub async fn conflict_leaves_the_transaction_usable<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(&dag, [insert(full_row(key(1)), [])]).await;
    let mut tx = begin(&dag).await;
    assert_error(
        tx.write(insert(full_row(key(1)), [])).await,
        "a conflict",
        is_conflict,
    );
    assert_error(
        tx.write(ItemWrite::new(
            key(1),
            RowWrite::Update(full_row(key(1))),
            Some(RowVersion(5)),
        ))
        .await,
        "a conflict",
        is_conflict,
    );
    tx.write(insert(full_row(key(2)), [blocked_by(key(1))]))
        .await
        .expect("a write after a conflict");
    tx.commit().await.expect("commit");
    assert_eq!(
        stored(&dag, &key(1)).await.item.blocking,
        BTreeSet::from([key(2)])
    );
}

/// A transaction dropped without commit leaves nothing, and releases the lock.
pub async fn dropped_transaction_leaves_nothing<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    {
        let mut tx = begin(&dag).await;
        tx.write(insert(full_row(key(1)), [blocked_by(key(2))]))
            .await
            .expect("an insert");
    }
    assert_eq!(dag.item(&key(1)).await.expect("a lock-free read"), None);
    assert_eq!(dag.item(&key(2)).await.expect("a lock-free read"), None);
    seed(&dag, [insert(full_row(key(3)), [])]).await;
    assert_eq!(read(&dag, &key(1)).await, None);
    assert!(read(&dag, &key(3)).await.is_some());
}

/// A malformed write is refused as invalid, writes nothing, and leaves the transaction usable.
pub async fn malformed_writes_are_invalid<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(
        &dag,
        [
            insert(full_row(key(1)), []),
            insert(full_row(key(5)), [blocked_by(key(2))]),
        ],
    )
    .await;
    let other_project = ItemKey::new(ProjectId("q".to_owned()), REPO, IssueNumber(3));
    let malformed = [
        ItemWrite::new(
            key(4),
            RowWrite::Insert(full_row(key(4))),
            Some(RowVersion::FIRST),
        ),
        ItemWrite::new(key(1), RowWrite::Update(full_row(key(1))), None),
        ItemWrite::new(key(4), RowWrite::Insert(full_row(key(6))), None),
        insert(full_row(key(4)), [blocked_by(other_project)]),
        insert(stub(key(4), ItemState::Open), [blocked_by(key(1))]),
        ItemWrite::new(
            key(1),
            RowWrite::Update(stub(key(1), ItemState::Open)),
            Some(RowVersion::FIRST),
        ),
        ItemWrite::new(key(2), RowWrite::Unchanged, Some(RowVersion::FIRST))
            .with_edges(BTreeSet::from([blocked_by(key(1))])),
    ];
    let mut tx = begin(&dag).await;
    for (index, write) in malformed.into_iter().enumerate() {
        let result = tx.write(write).await;
        assert!(
            matches!(&result, Err(error) if is_invalid(error)),
            "write {index}: expected invalid, got {result:?}"
        );
    }
    tx.commit().await.expect("commit after invalid writes");
    assert_eq!(read(&dag, &key(4)).await, None);
    assert_eq!(read(&dag, &key(6)).await, None);
    assert_eq!(stored(&dag, &key(1)).await.version, RowVersion::FIRST);
    assert_eq!(
        stored(&dag, &key(2)).await.item.row,
        stub(key(2), ItemState::Unknown)
    );
}
