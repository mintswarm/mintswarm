//! The work-item DAG specification: the cases every [`ItemDag`] passes, whatever its backend.
//!
//! Each case is a `pub async fn` that takes a factory making an empty store, whose database
//! holds the projects [`PROJECT`] and [`OTHER_PROJECT`], and panics when the store breaks the
//! contract. Every backend's
//! test file runs every case, one test each. The read cases read through both entry points, a
//! locked transaction and the lock-free reads, and require them to agree:
//!
//! - [`item_reads_fields_and_edges`]
//! - [`item_reads_a_stub`]
//! - [`node_kinds_and_issue_type_read_back`]
//! - [`stubs_and_demoted_rows_hold_no_issue_type`]
//! - [`tracker_fields_read_back`]
//! - [`tracker_marks_stamp_keep_and_clear`]
//! - [`stubs_and_demoted_rows_hold_no_tracker_fields`]
//! - [`a_tracker_only_update_raises_row_version`]
//! - [`item_of_an_absent_key_is_none`]
//! - [`open_blockers_counts_open_and_unknown_plus_unread`]
//! - [`lock_free_reads_see_committed_state_only`]
//! - [`full_row_write_creates_stubs_for_absent_targets`]
//! - [`stub_no_edge_points_at_is_deleted`]
//! - [`demoted_row_pointed_at_becomes_a_stub`]
//! - [`demoted_row_nobody_points_at_is_deleted`]
//! - [`update_upgrades_a_stub_in_place`]
//! - [`update_writes_bookkeeping_by_its_mark`]
//! - [`unchanged_write_stamps_the_row`]
//! - [`stale_row_version_conflicts_and_leaves_the_row`]
//! - [`insert_of_a_taken_key_conflicts`]
//! - [`update_of_a_missing_row_is_not_found`]
//! - [`conflict_leaves_the_transaction_usable`]
//! - [`dropped_transaction_leaves_nothing`]
//! - [`malformed_writes_are_invalid`]
//!
//! The pull row cases read through a locked transaction, and write every full row in the
//! project's tracker repository, as only that repository holds full rows:
//!
//! - [`pull_rows_read_back_and_write_by_version`]
//! - [`pull_marks_stamp_and_keep`]
//! - [`a_full_row_insert_links_pulls_naming_it`]
//! - [`a_stub_promoted_to_full_links_pulls_naming_it`]
//! - [`a_demotion_to_a_stub_clears_pull_links`]
//! - [`a_demotion_that_deletes_the_row_clears_pull_links`]
//! - [`a_link_to_no_full_row_is_invalid_and_delete_pull_reports_the_row`]
//!
//! The sweep's project-wide cases read without the lock, and write rows of [`OTHER_PROJECT`]
//! too, which neither read gives for [`PROJECT`]:
//!
//! - [`active_set_holds_admitted_admissible_and_blocking_stubs`]
//! - [`pull_stamps_give_each_pull_row_with_its_times_and_link`]

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::time::{Duration, SystemTime};

use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId};
use mintswarm_domain::item_dag::pull::{
    PullFacts, PullKey, PullRow, PullRowWrite, PullState, RequestedReviewer,
};
use mintswarm_domain::item_dag::{
    Blocker, Depth, Edge, EdgeKind, ItemKey, ItemProvenance, ItemRow, ItemState, NodeKind,
    RowWrite, Surface, TrackerFields,
};
use mintswarm_domain::tracker::{Assignee, Login};

use crate::item_dag::{
    ActiveItem, Bookkeeping, ItemDag, ItemWrite, LockedItems, Mark, PullStamp, PullWrite,
    StoredItem, StoredPull, TrackedItems, TrackedItemsError, Written,
};
use crate::store::RowVersion;

/// The project every case writes in; a Postgres database must hold it in `projects`.
pub const PROJECT: &str = "p";

/// A second project, whose rows the project-wide reads of [`PROJECT`] never give; a Postgres
/// database must hold it in `projects` too.
pub const OTHER_PROJECT: &str = "q";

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

/// The tracker fields of [`full_row`]: a title, an `msw-state`, a person assignee and an update
/// time in whole seconds, as a `timestamptz` keeps it.
pub fn tracker_fields() -> TrackerFields {
    TrackerFields {
        title: "A title".to_owned(),
        short_title: None,
        msw_state: Some("queued".to_owned()),
        assignees: vec![Assignee {
            login: Login("zmij".to_owned()),
            bot: false,
        }],
        updated_at: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)),
        closed_at: None,
    }
}

/// A full, trusted, admissible Implementation row of `key`, of type `Task`, open, with two
/// labels and [`tracker_fields`].
pub fn full_row(key: ItemKey) -> ItemRow {
    ItemRow {
        key,
        depth: Depth::Full,
        state: ItemState::Open,
        issue_type: Some("Task".to_owned()),
        kind: Some(NodeKind::Implementation),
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
        tracker: Some(tracker_fields()),
    }
}

/// The stub row of `key` in `state`.
fn stub(key: ItemKey, state: ItemState) -> ItemRow {
    ItemRow {
        key,
        depth: Depth::Stub,
        state,
        issue_type: None,
        kind: None,
        labels: Vec::new(),
        provenance: None,
        unread_blockers: 0,
        admissible: false,
        admitted: false,
        tracker: None,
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
        msw_state_since: Mark::Keep,
        waiting_since: Mark::Keep,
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

/// Full rows of every node kind, and of none, read back with their issue type, field for field:
/// a goal, an idea, an implementation, a `Triage` row with no kind and an untyped row.
pub async fn node_kinds_and_issue_type_read_back<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let typed = [
        (Some("Goal"), Some(NodeKind::Goal)),
        (Some("Idea"), Some(NodeKind::Idea)),
        (Some("Task"), Some(NodeKind::Implementation)),
        (Some("Triage"), None),
        (None, None),
    ];
    let rows: Vec<ItemRow> = typed
        .into_iter()
        .zip(1..)
        .map(|((issue_type, kind), issue)| ItemRow {
            issue_type: issue_type.map(str::to_owned),
            kind,
            admissible: kind.is_some_and(|kind| kind.work().is_some()),
            ..full_row(key(issue))
        })
        .collect();
    seed(&dag, rows.iter().map(|row| insert(row.clone(), []))).await;
    for row in &rows {
        let item = read(&dag, &row.key).await.expect("the row is read");
        assert_eq!(item.item.row, *row);
    }
}

/// A stub the store creates holds no issue type, and a demoted row that an edge points at
/// loses its issue type and kind.
pub async fn stubs_and_demoted_rows_hold_no_issue_type<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let goal = ItemRow {
        issue_type: Some("Goal".to_owned()),
        kind: Some(NodeKind::Goal),
        admissible: false,
        ..full_row(key(1))
    };
    seed(
        &dag,
        [
            insert(goal, []),
            insert(full_row(key(2)), [blocked_by(key(1)), blocked_by(key(3))]),
        ],
    )
    .await;
    let created = read(&dag, &key(3)).await.expect("the stub is read");
    assert_eq!(created.item.row.depth, Depth::Stub);
    assert_eq!(created.item.row.issue_type, None);
    seed(
        &dag,
        [ItemWrite::new(
            key(1),
            RowWrite::Demote {
                state: ItemState::Open,
            },
            Some(RowVersion::FIRST),
        )],
    )
    .await;
    let demoted = read(&dag, &key(1)).await.expect("the demoted row is read");
    assert_eq!(demoted.item.row, stub(key(1), ItemState::Open));
    assert_eq!(demoted.item.row.issue_type, None);
    assert_eq!(demoted.item.row.kind, None);
}

/// A full row reads back its tracker fields as written: the title, the short title and
/// `msw-state`, the assignees in order with their bot flags, and both tracker times; a row
/// without them reads back without them.
pub async fn tracker_fields_read_back<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let fields = TrackerFields {
        title: "feat(core): a title with \"quotes\"".to_owned(),
        short_title: Some("Short".to_owned()),
        msw_state: Some("implementing".to_owned()),
        assignees: vec![
            Assignee {
                login: Login("helper[bot]".to_owned()),
                bot: true,
            },
            Assignee {
                login: Login("zmij".to_owned()),
                bot: false,
            },
        ],
        updated_at: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_100)),
        closed_at: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_200)),
    };
    let row = ItemRow {
        tracker: Some(fields.clone()),
        ..full_row(key(1))
    };
    let bare = ItemRow {
        tracker: Some(TrackerFields {
            title: String::new(),
            short_title: None,
            msw_state: None,
            assignees: Vec::new(),
            updated_at: None,
            closed_at: None,
        }),
        ..full_row(key(2))
    };
    seed(&dag, [insert(row.clone(), []), insert(bare.clone(), [])]).await;
    let read_row = read(&dag, &key(1)).await.expect("the row is read");
    assert_eq!(read_row.item.row, row);
    assert_eq!(read_row.item.row.tracker, Some(fields));
    let read_bare = read(&dag, &key(2)).await.expect("the row is read");
    assert_eq!(read_bare.item.row, bare);
}

/// An `Insert` or `Update` sets `msw_state_since` and `waiting_since` by their marks (stamped
/// with the transaction's clock, kept or cleared; `Keep` on an insert leaves them `None`), and
/// an `Unchanged` write keeps both whatever its marks.
pub async fn tracker_marks_stamp_keep_and_clear<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let marked = |write: ItemWrite, msw_state_since: Mark, waiting_since: Mark| ItemWrite {
        bookkeeping: Bookkeeping {
            msw_state_since,
            waiting_since,
            ..Bookkeeping::default()
        },
        ..write
    };
    let update = |version: i64, msw_state_since: Mark, waiting_since: Mark| {
        marked(
            ItemWrite::new(
                key(1),
                RowWrite::Update(full_row(key(1))),
                Some(RowVersion(version)),
            ),
            msw_state_since,
            waiting_since,
        )
    };
    seed(
        &dag,
        [
            marked(insert(full_row(key(1)), []), Mark::Now, Mark::Now),
            marked(insert(full_row(key(2)), []), Mark::Keep, Mark::Keep),
        ],
    )
    .await;
    let inserted = stored(&dag, &key(1)).await;
    assert_eq!(inserted.msw_state_since, Some(inserted.reconciled_at));
    assert_eq!(inserted.waiting_since, Some(inserted.reconciled_at));
    let unmarked = stored(&dag, &key(2)).await;
    assert_eq!(unmarked.msw_state_since, None);
    assert_eq!(unmarked.waiting_since, None);

    let (_, kept) = write_alone(&dag, update(1, Mark::Keep, Mark::Keep)).await;
    assert!(kept.reconciled_at > inserted.reconciled_at);
    assert_eq!(kept.msw_state_since, inserted.msw_state_since);
    assert_eq!(kept.waiting_since, inserted.waiting_since);

    let (_, stamped) = write_alone(&dag, update(2, Mark::Now, Mark::Clear)).await;
    assert_eq!(stamped.msw_state_since, Some(stamped.reconciled_at));
    assert!(stamped.msw_state_since > inserted.msw_state_since);
    assert_eq!(stamped.waiting_since, None);

    let (_, restamped) = write_alone(&dag, update(3, Mark::Clear, Mark::Now)).await;
    assert_eq!(restamped.msw_state_since, None);
    assert_eq!(restamped.waiting_since, Some(restamped.reconciled_at));

    let unchanged = marked(
        ItemWrite::new(key(1), RowWrite::Unchanged, Some(RowVersion(4))),
        Mark::Now,
        Mark::Clear,
    );
    let (_, after) = write_alone(&dag, unchanged).await;
    assert!(after.reconciled_at > restamped.reconciled_at);
    assert_eq!(after.version, RowVersion(4));
    assert_eq!(
        after.msw_state_since, None,
        "an unchanged write keeps the marks"
    );
    assert_eq!(after.waiting_since, restamped.waiting_since);
}

/// A stub the store creates holds no tracker fields and neither mark, and a demotion clears
/// them all.
pub async fn stubs_and_demoted_rows_hold_no_tracker_fields<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let mut first = insert(full_row(key(1)), []);
    first.bookkeeping.msw_state_since = Mark::Now;
    first.bookkeeping.waiting_since = Mark::Now;
    seed(
        &dag,
        [
            first,
            insert(full_row(key(2)), [blocked_by(key(1)), blocked_by(key(3))]),
        ],
    )
    .await;
    let created = read(&dag, &key(3)).await.expect("the stub is read");
    assert_eq!(created.item.row.tracker, None);
    assert_eq!(created.msw_state_since, None);
    assert_eq!(created.waiting_since, None);
    let full = read(&dag, &key(1)).await.expect("the full row is read");
    assert!(full.msw_state_since.is_some() && full.waiting_since.is_some());
    seed(
        &dag,
        [ItemWrite::new(
            key(1),
            RowWrite::Demote {
                state: ItemState::Open,
            },
            Some(RowVersion::FIRST),
        )],
    )
    .await;
    let demoted = read(&dag, &key(1)).await.expect("the demoted row is read");
    assert_eq!(demoted.item.row, stub(key(1), ItemState::Open));
    assert_eq!(demoted.item.row.tracker, None);
    assert_eq!(demoted.msw_state_since, None);
    assert_eq!(demoted.waiting_since, None);
}

/// An `Update` that changes only the tracker fields raises the row's version and reads back the
/// new values.
pub async fn a_tracker_only_update_raises_row_version<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(&dag, [insert(full_row(key(1)), [])]).await;
    let changed = ItemRow {
        tracker: Some(TrackerFields {
            title: "Retitled".to_owned(),
            assignees: Vec::new(),
            ..tracker_fields()
        }),
        ..full_row(key(1))
    };
    let (written, after) = write_alone(
        &dag,
        ItemWrite::new(
            key(1),
            RowWrite::Update(changed.clone()),
            Some(RowVersion::FIRST),
        ),
    )
    .await;
    assert_eq!(written.version, Some(RowVersion(2)));
    assert_eq!(after.version, RowVersion(2));
    assert_eq!(after.item.row, changed);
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
        msw_state_since: Mark::Keep,
        waiting_since: Mark::Keep,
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

/// An `Update` of a stored stub upgrades it in place to a full row: it keeps the edges pointing
/// at it, takes the new edges with stubs for absent targets, and raises its version. A later
/// `Update` that replaces the edges deletes the stubs only the row pointed at.
pub async fn update_upgrades_a_stub_in_place<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(
        &dag,
        [
            insert(full_row(key(1)), [blocked_by(key(2))]),
            insert(full_row(key(5)), [blocked_by(key(3))]),
        ],
    )
    .await;
    let mut upgrade = ItemWrite::new(
        key(2),
        RowWrite::Update(full_row(key(2))),
        Some(RowVersion::FIRST),
    )
    .with_edges(BTreeSet::from([
        edge(EdgeKind::Parent, key(4)),
        blocked_by(key(3)),
        blocked_by(key(6)),
    ]));
    upgrade.stub_states = BTreeMap::from([(key(6), ItemState::Closed)]);
    upgrade.bookkeeping.judged_with = Some("abc123".to_owned());
    let written = seed(&dag, [upgrade]).await.remove(0);
    assert_eq!(written.version, Some(RowVersion(2)));
    assert_eq!(written.created, BTreeSet::from([key(4), key(6)]));
    assert!(written.deleted.is_empty());
    let item = read(&dag, &key(2)).await.expect("the upgraded row is read");
    assert_eq!(item.item.row, full_row(key(2)));
    assert_eq!(item.version, RowVersion(2));
    assert_eq!(item.judged_with.as_deref(), Some("abc123"));
    assert_eq!(item.item.parent, Some(key(4)));
    assert_eq!(
        item.item.blockers,
        vec![
            Blocker {
                key: key(3),
                state: ItemState::Unknown,
                depth: Depth::Stub,
            },
            Blocker {
                key: key(6),
                state: ItemState::Closed,
                depth: Depth::Stub,
            },
        ]
    );
    assert_eq!(item.item.blocking, BTreeSet::from([key(1)]));
    assert_eq!(
        stored(&dag, &key(6)).await.item.row,
        stub(key(6), ItemState::Closed)
    );

    let mut replace = full_row(key(2));
    replace.state = ItemState::Closed;
    let written = seed(
        &dag,
        [ItemWrite::new(
            key(2),
            RowWrite::Update(replace.clone()),
            Some(RowVersion(2)),
        )
        .with_edges(BTreeSet::from([blocked_by(key(7))]))],
    )
    .await
    .remove(0);
    assert_eq!(written.version, Some(RowVersion(3)));
    assert_eq!(written.created, BTreeSet::from([key(7)]));
    assert_eq!(written.deleted, BTreeSet::from([key(4), key(6)]));
    let item = read(&dag, &key(2)).await.expect("the row is read");
    assert_eq!(item.item.row, replace);
    assert_eq!(item.version, RowVersion(3));
    assert_eq!(item.item.parent, None);
    assert_eq!(
        item.item
            .blockers
            .iter()
            .map(|blocker| blocker.key.clone())
            .collect::<Vec<_>>(),
        vec![key(7)]
    );
    assert_eq!(item.item.blocking, BTreeSet::from([key(1)]));
    for gone in [4, 6] {
        assert_eq!(read(&dag, &key(gone)).await, None);
    }
    let kept = read(&dag, &key(3)).await.expect("a stub still pointed at");
    assert_eq!(kept.item.blocking, BTreeSet::from([key(5)]));
}

/// Lets the stores' clocks move on, so that each transaction stamps a later time than the one
/// before.
async fn tick() {
    tokio::time::sleep(Duration::from_millis(5)).await;
}

/// Commits `write` in a transaction of its own, after the clock has moved on, and gives the
/// row as stored.
async fn write_alone<D: ItemDag>(dag: &D, write: ItemWrite) -> (Written, StoredItem) {
    tick().await;
    let key = write.key.clone();
    let written = seed(dag, [write]).await.remove(0);
    let item = read(dag, &key).await.expect("the written row is read");
    (written, item)
}

/// An `Update` writes `judged_with` as given, `None` included, sets `inadmissible_since` by its
/// mark (stamped now, kept or cleared), stamps `reconciled_at` and raises the version.
pub async fn update_writes_bookkeeping_by_its_mark<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let mut first = insert(full_row(key(1)), []);
    first.bookkeeping.judged_with = Some("aaa".to_owned());
    seed(&dag, [first]).await;
    let inserted = stored(&dag, &key(1)).await;
    assert_eq!(inserted.inadmissible_since, None);
    assert_eq!(inserted.judged_with.as_deref(), Some("aaa"));

    let update = |version: i64, judged_with: Option<&str>, mark: Mark| {
        let mut row = full_row(key(1));
        row.admissible = mark == Mark::Clear;
        let mut write = ItemWrite::new(key(1), RowWrite::Update(row), Some(RowVersion(version)));
        write.bookkeeping = Bookkeeping {
            judged_with: judged_with.map(str::to_owned),
            inadmissible_since: mark,
            msw_state_since: Mark::Keep,
            waiting_since: Mark::Keep,
        };
        write
    };

    let (written, now) = write_alone(&dag, update(1, Some("bbb"), Mark::Now)).await;
    assert_eq!(written.version, Some(RowVersion(2)));
    assert_eq!(now.version, RowVersion(2));
    assert_eq!(now.judged_with.as_deref(), Some("bbb"));
    assert!(now.reconciled_at > inserted.reconciled_at);
    assert_eq!(now.inadmissible_since, Some(now.reconciled_at));

    let (_, kept) = write_alone(&dag, update(2, None, Mark::Keep)).await;
    assert_eq!(kept.version, RowVersion(3));
    assert_eq!(kept.judged_with, None);
    assert!(kept.reconciled_at > now.reconciled_at);
    assert_eq!(kept.inadmissible_since, now.inadmissible_since);

    let (_, cleared) = write_alone(&dag, update(3, Some("ccc"), Mark::Clear)).await;
    assert_eq!(cleared.version, RowVersion(4));
    assert_eq!(cleared.judged_with.as_deref(), Some("ccc"));
    assert!(cleared.reconciled_at > kept.reconciled_at);
    assert_eq!(cleared.inadmissible_since, None);
    assert!(cleared.item.row.admissible);
}

/// An `Unchanged` write records a read of the row: it writes `judged_with` as given and stamps
/// `reconciled_at`, and keeps `inadmissible_since` whatever its mark. With no edges it keeps
/// the version and touches no other row; with edges it replaces them and raises the version.
pub async fn unchanged_write_stamps_the_row<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let mut first = insert(full_row(key(1)), [blocked_by(key(2))]);
    first.bookkeeping = Bookkeeping {
        judged_with: Some("aaa".to_owned()),
        inadmissible_since: Mark::Now,
        msw_state_since: Mark::Keep,
        waiting_since: Mark::Keep,
    };
    seed(&dag, [first]).await;
    let before = stored(&dag, &key(1)).await;
    let stub_before = stored(&dag, &key(2)).await;
    let since: Option<SystemTime> = before.inadmissible_since;
    assert!(since.is_some());

    let mut unchanged = ItemWrite::new(key(1), RowWrite::Unchanged, Some(RowVersion::FIRST));
    unchanged.bookkeeping = Bookkeeping {
        judged_with: Some("bbb".to_owned()),
        inadmissible_since: Mark::Clear,
        msw_state_since: Mark::Keep,
        waiting_since: Mark::Keep,
    };
    let (written, after) = write_alone(&dag, unchanged).await;
    assert_eq!(
        written,
        Written {
            version: Some(RowVersion::FIRST),
            ..Written::default()
        }
    );
    assert_eq!(after.version, RowVersion::FIRST);
    assert_eq!(after.judged_with.as_deref(), Some("bbb"));
    assert!(after.reconciled_at > before.reconciled_at);
    assert_eq!(after.inadmissible_since, since);
    assert_eq!(after.item, before.item);
    assert_eq!(stored(&dag, &key(2)).await, stub_before);

    let mut none = ItemWrite::new(key(1), RowWrite::Unchanged, Some(RowVersion::FIRST));
    none.bookkeeping.inadmissible_since = Mark::Now;
    let (_, unjudged) = write_alone(&dag, none).await;
    assert_eq!(unjudged.version, RowVersion::FIRST);
    assert_eq!(unjudged.judged_with, None);
    assert!(unjudged.reconciled_at > after.reconciled_at);
    assert_eq!(unjudged.inadmissible_since, since);

    let mut edges = ItemWrite::new(key(1), RowWrite::Unchanged, Some(RowVersion::FIRST))
        .with_edges(BTreeSet::from([blocked_by(key(3))]));
    edges.bookkeeping.judged_with = Some("ccc".to_owned());
    let (written, rewired) = write_alone(&dag, edges).await;
    assert_eq!(written.version, Some(RowVersion(2)));
    assert_eq!(written.created, BTreeSet::from([key(3)]));
    assert_eq!(written.deleted, BTreeSet::from([key(2)]));
    assert_eq!(rewired.version, RowVersion(2));
    assert_eq!(rewired.judged_with.as_deref(), Some("ccc"));
    assert!(rewired.reconciled_at > unjudged.reconciled_at);
    assert_eq!(rewired.inadmissible_since, since);
    assert_eq!(rewired.item.row, before.item.row);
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
        ItemWrite::new(key(1), RowWrite::Unchanged, Some(RowVersion::FIRST)),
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
        ItemWrite::new(key(1), RowWrite::Unchanged, Some(RowVersion::FIRST)),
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

/// The key of pull request `number` in the project's repository.
fn pull_key(number: u64) -> PullKey {
    PullKey::new(ProjectId(PROJECT.to_owned()), REPO, PrNumber(number))
}

/// The facts of an open, ready pull request on `branch`, with a requested bot, a team, an
/// approval and times in whole seconds, as a `timestamptz` keeps them.
fn pull_facts(branch: &str) -> PullFacts {
    let at = |seconds| Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds));
    PullFacts {
        title: "A pull".to_owned(),
        head_branch: branch.to_owned(),
        head_sha: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        state: PullState::Open,
        draft: false,
        requested_reviewers: vec![RequestedReviewer {
            login: Login("bee[bot]".to_owned()),
            bot: true,
        }],
        requested_teams: vec!["core".to_owned()],
        approved_by: vec![Login("alice".to_owned())],
        changes_requested_by: vec![Login("bob".to_owned())],
        created_at: at(1_800_000_000),
        updated_at: at(1_800_000_600),
        merged_at: None,
        closed_at: None,
    }
}

/// The row of pull request `number` on `branch`, linked to `item`.
fn pull_row(number: u64, branch: &str, item: Option<ItemKey>) -> PullRow {
    PullRow::new(pull_key(number), pull_facts(branch), item)
}

/// A write inserting `row`, stamping `ready_at` by `ready_at`.
fn insert_pull(row: PullRow, ready_at: Mark) -> PullWrite {
    PullWrite {
        key: row.key.clone(),
        row: PullRowWrite::Insert(row),
        expected: None,
        phase_since: Mark::Now,
        ready_at,
    }
}

/// A write of `row` over the stored version `expected`, with its marks.
fn update_pull(row: PullRow, expected: RowVersion, phase_since: Mark, ready_at: Mark) -> PullWrite {
    PullWrite {
        key: row.key.clone(),
        row: PullRowWrite::Update(row),
        expected: Some(expected),
        phase_since,
        ready_at,
    }
}

/// The pull row of `key`, read in a locked transaction.
async fn read_pull<D: ItemDag>(dag: &D, key: &PullKey) -> Option<StoredPull> {
    let mut tx = begin(dag).await;
    let pull = tx.pull(key).await.expect("a locked pull read");
    tx.rollback().await.expect("rollback of a read");
    pull
}

/// The committed pull row of `key`, which must exist.
async fn stored_pull<D: ItemDag>(dag: &D, key: &PullKey) -> StoredPull {
    read_pull(dag, key)
        .await
        .unwrap_or_else(|| panic!("no pull row for {key:?}"))
}

/// Commits `write` in a transaction of its own, after the clock has moved on, and gives the
/// result.
async fn write_pull_alone<D: ItemDag>(
    dag: &D,
    write: PullWrite,
) -> Result<RowVersion, TrackedItemsError> {
    tick().await;
    let mut tx = begin(dag).await;
    let result = tx.write_pull(write).await;
    tx.commit().await.expect("commit of a pull write");
    result
}

/// Commits the node writes `writes` after the clock has moved on.
async fn seed_later<D: ItemDag>(dag: &D, writes: impl IntoIterator<Item = ItemWrite>) {
    tick().await;
    seed(dag, writes).await;
}

/// Panics unless `after` is `before` with its link set to `item`, its version raised by one
/// and its `reconciled_at` moved on.
fn assert_relinked(before: &StoredPull, after: &StoredPull, item: Option<ItemKey>) {
    assert_eq!(after.row.item, item);
    assert_eq!(
        PullRow {
            item: before.row.item.clone(),
            ..after.row.clone()
        },
        before.row
    );
    assert_eq!(after.version, before.version.next());
    assert!(after.reconciled_at > before.reconciled_at);
    assert_eq!(after.phase_since, before.phase_since);
    assert_eq!(after.ready_at, before.ready_at);
}

/// A pull row reads back field for field, unlinked or linked to a full row; an `Update` by
/// version raises the version and an `Unchanged` write only stamps it; a stale version and a
/// taken key conflict, and a write of a missing row is not found.
pub async fn pull_rows_read_back_and_write_by_version<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(&dag, [insert(full_row(key(12)), [])]).await;
    let unlinked = pull_row(1, "desing/frontend", None);
    let linked = pull_row(2, "feat/12-x", Some(key(12)));
    assert_eq!(unlinked.head_item, None);
    assert_eq!(linked.head_item, Some(IssueNumber(12)));
    for row in [&unlinked, &linked] {
        let version = write_pull_alone(&dag, insert_pull(row.clone(), Mark::Keep)).await;
        assert_eq!(version.ok(), Some(RowVersion::FIRST));
        let stored = stored_pull(&dag, &row.key).await;
        assert_eq!(stored.row, *row);
        assert_eq!(stored.version, RowVersion::FIRST);
        assert_eq!(stored.ready_at, None);
    }
    assert_error(
        write_pull_alone(&dag, insert_pull(linked.clone(), Mark::Keep)).await,
        "a conflict",
        is_conflict,
    );

    let before = stored_pull(&dag, &linked.key).await;
    let mut retitled = linked.clone();
    retitled.facts.title = "Retitled".to_owned();
    let version = write_pull_alone(
        &dag,
        update_pull(retitled.clone(), RowVersion::FIRST, Mark::Keep, Mark::Keep),
    )
    .await;
    assert_eq!(version.ok(), Some(RowVersion::FIRST.next()));
    let after = stored_pull(&dag, &linked.key).await;
    assert_eq!(after.row, retitled);
    assert!(after.reconciled_at > before.reconciled_at);
    assert_error(
        write_pull_alone(
            &dag,
            update_pull(linked.clone(), RowVersion::FIRST, Mark::Keep, Mark::Keep),
        )
        .await,
        "a conflict",
        is_conflict,
    );
    assert_eq!(stored_pull(&dag, &linked.key).await, after);

    let unchanged = PullWrite {
        key: linked.key.clone(),
        row: PullRowWrite::Unchanged,
        expected: Some(after.version),
        phase_since: Mark::Now,
        ready_at: Mark::Now,
    };
    let version = write_pull_alone(&dag, unchanged).await;
    assert_eq!(version.ok(), Some(after.version));
    let stamped = stored_pull(&dag, &linked.key).await;
    assert_eq!(stamped.row, after.row);
    assert_eq!(stamped.version, after.version);
    assert_eq!(stamped.phase_since, after.phase_since);
    assert_eq!(stamped.ready_at, None);
    assert!(stamped.reconciled_at > after.reconciled_at);

    assert_error(
        write_pull_alone(
            &dag,
            update_pull(
                pull_row(3, "feat/12-x", None),
                RowVersion::FIRST,
                Mark::Keep,
                Mark::Keep,
            ),
        )
        .await,
        "not found",
        is_not_found,
    );
    assert_eq!(read_pull(&dag, &pull_key(3)).await, None);
}

/// An insert stamps `phase_since` and stamps `ready_at` only when told to; an update stamps,
/// keeps or clears `ready_at` by its mark and stamps `phase_since` only when told to.
pub async fn pull_marks_stamp_and_keep<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let row = pull_row(1, "feat/12-x", None);
    write_pull_alone(&dag, insert_pull(row.clone(), Mark::Keep))
        .await
        .expect("the insert");
    let first = stored_pull(&dag, &row.key).await;
    assert_eq!(first.phase_since, first.reconciled_at);
    assert_eq!(first.ready_at, None);

    write_pull_alone(
        &dag,
        update_pull(row.clone(), first.version, Mark::Keep, Mark::Now),
    )
    .await
    .expect("the update stamping ready_at");
    let ready = stored_pull(&dag, &row.key).await;
    assert_eq!(ready.phase_since, first.phase_since);
    assert_eq!(ready.ready_at, Some(ready.reconciled_at));

    write_pull_alone(
        &dag,
        update_pull(row.clone(), ready.version, Mark::Now, Mark::Keep),
    )
    .await
    .expect("the update stamping phase_since");
    let moved = stored_pull(&dag, &row.key).await;
    assert_eq!(moved.phase_since, moved.reconciled_at);
    assert!(moved.phase_since > ready.phase_since);
    assert_eq!(moved.ready_at, ready.ready_at);

    write_pull_alone(
        &dag,
        update_pull(row.clone(), moved.version, Mark::Keep, Mark::Clear),
    )
    .await
    .expect("the update clearing ready_at");
    let cleared = stored_pull(&dag, &row.key).await;
    assert_eq!(cleared.phase_since, moved.phase_since);
    assert_eq!(cleared.ready_at, None);

    let other = pull_row(2, "feat/13-x", None);
    write_pull_alone(&dag, insert_pull(other.clone(), Mark::Now))
        .await
        .expect("the insert stamping ready_at");
    let stamped = stored_pull(&dag, &other.key).await;
    assert_eq!(stamped.ready_at, Some(stamped.reconciled_at));
}

/// An insert of a full row links the unlinked pull rows of the project whose `head_item` is its
/// issue, raising their versions and stamping them; other pull rows stay as they were.
pub async fn a_full_row_insert_links_pulls_naming_it<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    for row in [
        pull_row(1, "feat/12-x", None),
        pull_row(2, "mintswarm/12-y", None),
        pull_row(3, "feat/13-x", None),
    ] {
        write_pull_alone(&dag, insert_pull(row, Mark::Now))
            .await
            .expect("a pull insert");
    }
    let before: Vec<StoredPull> = pulls_of(&dag, [1, 2, 3]).await;
    seed_later(&dag, [insert(full_row(key(12)), [])]).await;
    let after: Vec<StoredPull> = pulls_of(&dag, [1, 2, 3]).await;
    assert_relinked(&before[0], &after[0], Some(key(12)));
    assert_relinked(&before[1], &after[1], Some(key(12)));
    assert_eq!(after[2], before[2]);
}

/// The pull rows of `numbers`, read one after another.
async fn pulls_of<D: ItemDag>(dag: &D, numbers: impl IntoIterator<Item = u64>) -> Vec<StoredPull> {
    let mut pulls = Vec::new();
    for number in numbers {
        pulls.push(stored_pull(dag, &pull_key(number)).await);
    }
    pulls
}

/// An update that promotes a stub to a full row links the pull rows naming it.
pub async fn a_stub_promoted_to_full_links_pulls_naming_it<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(&dag, [insert(full_row(key(1)), [blocked_by(key(12))])]).await;
    write_pull_alone(&dag, insert_pull(pull_row(1, "feat/12-x", None), Mark::Now))
        .await
        .expect("a pull insert");
    let before = stored_pull(&dag, &pull_key(1)).await;
    let stub = stored(&dag, &key(12)).await;
    assert_eq!(stub.item.row.depth, Depth::Stub);
    seed_later(
        &dag,
        [ItemWrite::new(
            key(12),
            RowWrite::Update(full_row(key(12))),
            Some(stub.version),
        )],
    )
    .await;
    let after = stored_pull(&dag, &pull_key(1)).await;
    assert_relinked(&before, &after, Some(key(12)));
}

/// A demotion of a full row that an edge still points at keeps it as a stub and clears the
/// links to it, raising each pull row's version and stamping it.
pub async fn a_demotion_to_a_stub_clears_pull_links<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(
        &dag,
        [
            insert(full_row(key(12)), []),
            insert(full_row(key(1)), [blocked_by(key(12))]),
        ],
    )
    .await;
    write_pull_alone(
        &dag,
        insert_pull(pull_row(1, "feat/12-x", Some(key(12))), Mark::Now),
    )
    .await
    .expect("a linked pull insert");
    let before = stored_pull(&dag, &pull_key(1)).await;
    let full = stored(&dag, &key(12)).await;
    seed_later(
        &dag,
        [ItemWrite::new(
            key(12),
            RowWrite::Demote {
                state: ItemState::Open,
            },
            Some(full.version),
        )],
    )
    .await;
    assert_eq!(stored(&dag, &key(12)).await.item.row.depth, Depth::Stub);
    let after = stored_pull(&dag, &pull_key(1)).await;
    assert_relinked(&before, &after, None);
    assert_eq!(after.row.head_item, Some(IssueNumber(12)));
}

/// A demotion of a full row that no edge points at deletes it and clears the links to it,
/// raising each pull row's version and stamping it; the pull rows stay.
pub async fn a_demotion_that_deletes_the_row_clears_pull_links<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(&dag, [insert(full_row(key(12)), [])]).await;
    write_pull_alone(
        &dag,
        insert_pull(pull_row(1, "feat/12-x", Some(key(12))), Mark::Now),
    )
    .await
    .expect("a linked pull insert");
    let before = stored_pull(&dag, &pull_key(1)).await;
    seed_later(
        &dag,
        [ItemWrite::new(
            key(12),
            RowWrite::Demote {
                state: ItemState::Closed,
            },
            Some(RowVersion::FIRST),
        )],
    )
    .await;
    assert_eq!(read(&dag, &key(12)).await, None);
    let after = stored_pull(&dag, &pull_key(1)).await;
    assert_relinked(&before, &after, None);
}

/// A link to no row, to a stub, to another issue than the head item or into another project is
/// invalid, as an insert without a `phase_since` stamp and a cleared `phase_since` are, and
/// leaves nothing; `delete_pull` reports whether a row went.
pub async fn a_link_to_no_full_row_is_invalid_and_delete_pull_reports_the_row<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(
        &dag,
        [
            insert(full_row(key(1)), [blocked_by(key(12))]),
            insert(full_row(key(13)), []),
        ],
    )
    .await;
    write_pull_alone(&dag, insert_pull(pull_row(5, "feat/13-x", None), Mark::Now))
        .await
        .expect("a pull insert");
    let other_project = ItemKey::new(ProjectId("q".to_owned()), REPO, IssueNumber(13));
    let unstamped = PullWrite {
        phase_since: Mark::Keep,
        ..insert_pull(pull_row(6, "feat/13-x", None), Mark::Keep)
    };
    let malformed = [
        insert_pull(pull_row(1, "feat/14-x", Some(key(14))), Mark::Now),
        insert_pull(pull_row(2, "feat/12-x", Some(key(12))), Mark::Now),
        insert_pull(pull_row(3, "feat/12-x", Some(key(13))), Mark::Now),
        insert_pull(pull_row(4, "feat/13-x", Some(other_project)), Mark::Now),
        unstamped,
        update_pull(
            pull_row(5, "feat/13-x", None),
            RowVersion::FIRST,
            Mark::Clear,
            Mark::Keep,
        ),
    ];
    let mut tx = begin(&dag).await;
    for (index, write) in malformed.into_iter().enumerate() {
        let result = tx.write_pull(write).await;
        assert!(
            matches!(&result, Err(error) if is_invalid(error)),
            "write {index}: expected invalid, got {result:?}"
        );
    }
    tx.commit().await.expect("commit after invalid writes");
    for number in [1, 2, 3, 4, 6] {
        assert_eq!(read_pull(&dag, &pull_key(number)).await, None);
    }
    assert_eq!(
        stored_pull(&dag, &pull_key(5)).await.version,
        RowVersion::FIRST
    );

    let mut tx = begin(&dag).await;
    assert!(tx.delete_pull(&pull_key(5)).await.expect("a delete"));
    assert!(!tx.delete_pull(&pull_key(5)).await.expect("a second delete"));
    tx.commit().await.expect("commit of the delete");
    assert_eq!(read_pull(&dag, &pull_key(5)).await, None);
}

/// `active_set` gives each admitted or admissible row, full, and each stub an admitted open row
/// is blocked by, in any repository, each once and sorted by key. A row that is neither, a full
/// blocker that is neither, a stub blocking only an admitted closed row or a row that is not
/// admitted, and every row of another project are left out.
pub async fn active_set_holds_admitted_admissible_and_blocking_stubs<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let row = |issue, admitted, admissible, state| ItemRow {
        admitted,
        admissible,
        state,
        ..full_row(key(issue))
    };
    let other = |issue| {
        ItemKey::new(
            ProjectId(OTHER_PROJECT.to_owned()),
            REPO,
            IssueNumber(issue),
        )
    };
    seed(
        &dag,
        [
            insert(row(3, false, false, ItemState::Open), []),
            insert(
                row(1, true, false, ItemState::Open),
                [
                    blocked_by(key(10)),
                    blocked_by(key_in(OTHER, 13)),
                    blocked_by(key(3)),
                ],
            ),
            insert(row(2, false, true, ItemState::Open), [blocked_by(key(12))]),
            insert(
                row(4, true, false, ItemState::Closed),
                [blocked_by(key(11))],
            ),
            insert(row(5, false, false, ItemState::Open), [blocked_by(key(14))]),
            insert(
                ItemRow {
                    admitted: true,
                    ..full_row(other(1))
                },
                [blocked_by(other(10))],
            ),
            insert(full_row(other(2)), []),
        ],
    )
    .await;
    let mut expected = vec![
        ActiveItem {
            key: key(1),
            full: true,
        },
        ActiveItem {
            key: key(2),
            full: true,
        },
        ActiveItem {
            key: key(4),
            full: true,
        },
        ActiveItem {
            key: key(10),
            full: false,
        },
        ActiveItem {
            key: key_in(OTHER, 13),
            full: false,
        },
    ];
    expected.sort_by(|a, b| a.key.cmp(&b.key));
    let project = ProjectId(PROJECT.to_owned());
    assert_eq!(
        dag.active_set(&project).await.expect("the active set"),
        expected
    );
    let empty = ProjectId("none".to_owned());
    assert_eq!(dag.active_set(&empty).await.expect("an empty set"), []);
}

/// `pull_stamps` gives every pull row of the project, sorted by key, with its `updated_at`, its
/// `closed_at` and whether it is linked, and no row of another project.
pub async fn pull_stamps_give_each_pull_row_with_its_times_and_link<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(&dag, [insert(full_row(key(12)), [])]).await;
    let closed_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_900);
    let mut closed = pull_facts("feat/13-x");
    closed.state = PullState::Closed;
    closed.closed_at = Some(closed_at);
    closed.updated_at = None;
    let other = PullKey::new(ProjectId(OTHER_PROJECT.to_owned()), REPO, PrNumber(4));
    for row in [
        pull_row(2, "feat/12-x", Some(key(12))),
        PullRow::new(pull_key(1), closed, None),
        PullRow::new(other, pull_facts("feat/12-x"), None),
    ] {
        write_pull_alone(&dag, insert_pull(row, Mark::Now))
            .await
            .expect("a pull insert");
    }
    let updated_at = pull_facts("feat/12-x").updated_at;
    let project = ProjectId(PROJECT.to_owned());
    assert_eq!(
        dag.pull_stamps(&project).await.expect("the pull stamps"),
        vec![
            PullStamp {
                key: pull_key(1),
                updated_at: None,
                closed_at: Some(closed_at),
                linked: false,
            },
            PullStamp {
                key: pull_key(2),
                updated_at,
                closed_at: None,
                linked: true,
            },
        ]
    );
}
