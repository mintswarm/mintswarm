//! The work-item DAG specification: the cases every [`ItemDag`] passes, whatever its backend.
//!
//! Each case is a `pub async fn` that takes a factory making an empty store, whose database
//! holds a project [`PROJECT`] as [`project_view`] reads it, with a decision tracker whose
//! locator is `o/r` and one code repository `o/r` on GitHub (and, for the sweep's project-wide
//! cases only, a second project [`OTHER_PROJECT`]), and panics when the store breaks the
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
//! - [`item_writes_report_the_pull_rows_they_link_and_unlink`]
//!
//! The item source cases read through a locked transaction:
//!
//! - [`sources_add_once_and_read_back`]
//! - [`sources_need_a_full_row`]
//! - [`sources_survive_a_demotion_and_go_with_the_row`]
//! - [`dropped_transaction_leaves_no_sources`]
//!
//! The watch event case takes a factory that gives the store with the watch log its
//! [`append_events`](TrackedItems::append_events) reach: the memory store made
//! `with_watch_log`, or a Postgres watch log on the store's database.
//!
//! - [`appended_events_reach_the_watch_log_on_commit_only`]
//!
//! The sweep's project-wide cases read without the lock, and write rows of [`OTHER_PROJECT`]
//! too, which neither read gives for [`PROJECT`]:
//!
//! - [`active_set_holds_admitted_admissible_and_blocking_stubs`]
//! - [`pull_stamps_give_each_pull_row_with_its_times_and_link`]
//!
//! The Control API's reads (`projects`, `list`, `pulls` and `pull`) read the committed state
//! without the lock:
//!
//! - [`projects_list_and_page`]
//! - [`list_returns_full_rows_newest_first_with_edges_and_pulls`]
//! - [`list_refs_carry_state_and_depth`]
//! - [`list_filters_narrow_and_combine`]
//! - [`list_pages_repeat_no_row_under_inserts`]
//! - [`pulls_filter_order_and_page`]
//! - [`lock_free_pull_matches_the_locked_read`]
//! - [`reads_of_an_unknown_project_or_key_find_nothing`]

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId};
use mintswarm_domain::item_dag::pull::{
    PullFacts, PullKey, PullPhase, PullRow, PullRowWrite, PullState, RequestedReviewer,
};
use mintswarm_domain::item_dag::{
    Blocker, Depth, Edge, EdgeKind, ItemKey, ItemProvenance, ItemRow, ItemState, NodeKind,
    RowWrite, Surface, TrackerFields,
};
use mintswarm_domain::tracker::{Assignee, Login, RepoRole};
use mintswarm_proto::watch::v1::{WatchEvent, WatchFilter};

use crate::item_dag::sources::SourceItem;
use crate::item_dag::{
    ActiveItem, Bookkeeping, ItemCursor, ItemDag, ItemFilter, ItemQuery, ItemSelect, ItemWrite,
    Listed, ListedItem, ListedPull, LockedItems, Mark, NodeRef, ProjectQuery, ProjectView,
    PullCursor, PullFilter, PullQuery, PullStamp, PullWrite, StoredItem, StoredPull, TrackedItems,
    TrackedItemsError, Written,
};
use crate::store::RowVersion;
use crate::watch::item_events::{item_changed, pull_changed};
use crate::watch::{Filter, ITEM_CHANGED_KIND, PULL_CHANGED_KIND, WatchLog};

/// The SQL text of the Postgres store's item page query, for a test that watches a reader
/// wait in it.
pub const ITEMS_PAGE_SQL: &str = crate::item_dag::sql::ITEMS_PAGE;

/// The SQL text of the Postgres store's pull page query, as [`ITEMS_PAGE_SQL`].
pub const PULLS_PAGE_SQL: &str = crate::item_dag::sql::PULLS_PAGE;

/// The SQL text of the Postgres store's one-pull query, as [`ITEMS_PAGE_SQL`].
pub const PULL_ONE_SQL: &str = crate::item_dag::sql::PULL_ONE;

/// The project every case writes in; a Postgres database must hold it in `projects`.
pub const PROJECT: &str = "p";

/// A second project, whose rows the project-wide reads of [`PROJECT`] never give; a Postgres
/// database must hold it in `projects` too for the sweep's project-wide cases, and only for
/// them, as the project reads give every project the database holds.
pub const OTHER_PROJECT: &str = "q";

/// The project's repository: its decision tracker's locator and its code repository.
const REPO: &str = "o/r";

/// The project as the Control API's reads give it.
pub fn project_view() -> ProjectView {
    ProjectView {
        project: ProjectId(PROJECT.to_owned()),
        tracker_locator: REPO.to_owned(),
        repositories: vec![(Host::Github, REPO.to_owned())],
    }
}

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
        admitted_permission: None,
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
        admitted_permission: None,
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

/// `admitted_permission` is written as given beside `judged_with` by an insert, an update and
/// an `Unchanged` write, reads back through a list page with each row's issue in place, is
/// cleared by a demotion to a stub, and is held by no stub the store creates.
pub async fn admitted_permission_is_kept_beside_judged_with_and_cleared_on_demotion<D, F, Fut>(
    make: F,
) where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let mut main = insert(full_row(key(1)), [blocked_by(key(3))]);
    main.bookkeeping.judged_with = Some("aaa".to_owned());
    main.bookkeeping.admitted_permission = Some(RepoRole::Write);
    seed(&dag, [main, insert(full_row(key(2)), [blocked_by(key(1))])]).await;
    let inserted = stored(&dag, &key(1)).await;
    assert_eq!(inserted.judged_with.as_deref(), Some("aaa"));
    assert_eq!(inserted.admitted_permission, Some(RepoRole::Write));
    assert_eq!(stored(&dag, &key(2)).await.admitted_permission, None);
    let stub = stored(&dag, &key(3)).await;
    assert_eq!(stub.item.row.depth, Depth::Stub);
    assert_eq!(stub.admitted_permission, None);

    let listed = list(&dag, &page(ItemFilter::default(), None, 10)).await;
    let mut held: Vec<(u64, Option<RepoRole>)> = listed
        .rows
        .iter()
        .map(|item| {
            (
                item.stored.item.row.key.issue().0,
                item.stored.admitted_permission,
            )
        })
        .collect();
    held.sort_by_key(|(issue, _)| *issue);
    assert_eq!(held, [(1, Some(RepoRole::Write)), (2, None)]);

    let mut update = ItemWrite::new(
        key(1),
        RowWrite::Update(full_row(key(1))),
        Some(RowVersion::FIRST),
    );
    update.bookkeeping.judged_with = Some("bbb".to_owned());
    update.bookkeeping.admitted_permission = Some(RepoRole::Admin);
    let (_, updated) = write_alone(&dag, update).await;
    assert_eq!(updated.judged_with.as_deref(), Some("bbb"));
    assert_eq!(updated.admitted_permission, Some(RepoRole::Admin));

    let mut unchanged = ItemWrite::new(key(1), RowWrite::Unchanged, Some(updated.version));
    unchanged.bookkeeping.judged_with = Some("ccc".to_owned());
    let (_, stamped) = write_alone(&dag, unchanged).await;
    assert_eq!(stamped.judged_with.as_deref(), Some("ccc"));
    assert_eq!(stamped.admitted_permission, None);

    let mut again = ItemWrite::new(key(1), RowWrite::Unchanged, Some(stamped.version));
    again.bookkeeping.judged_with = Some("ccc".to_owned());
    again.bookkeeping.admitted_permission = Some(RepoRole::Maintain);
    let (_, restamped) = write_alone(&dag, again).await;
    assert_eq!(restamped.admitted_permission, Some(RepoRole::Maintain));

    seed(
        &dag,
        [ItemWrite::new(
            key(1),
            RowWrite::Demote {
                state: ItemState::Closed,
            },
            Some(restamped.version),
        )],
    )
    .await;
    let demoted = read(&dag, &key(1))
        .await
        .expect("the pointed-at stub stays");
    assert_eq!(demoted.item.row.depth, Depth::Stub);
    assert_eq!(demoted.judged_with, None);
    assert_eq!(demoted.admitted_permission, None);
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
            admitted_permission: None,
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
        admitted_permission: None,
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
        admitted_permission: None,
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

/// A write that inserts a full row reports the pull rows it links in `linked`, and a demotion
/// reports the pull rows it unlinks in `unlinked`; neither reports a pull row it left alone.
pub async fn item_writes_report_the_pull_rows_they_link_and_unlink<D, F, Fut>(make: F)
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
    let inserted = seed(&dag, [insert(full_row(key(12)), [])]).await;
    assert_eq!(
        inserted[0].linked,
        BTreeSet::from([pull_key(1), pull_key(2)])
    );
    assert!(inserted[0].unlinked.is_empty());
    let demoted = seed(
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
    assert!(demoted[0].linked.is_empty());
    assert_eq!(
        demoted[0].unlinked,
        BTreeSet::from([pull_key(1), pull_key(2)])
    );
}

/// The kinds and subject numbers of the plane item and pull events `log` holds, in log order.
async fn plane_events<L: WatchLog>(log: &L) -> Vec<(String, u64)> {
    let filter = Filter::new(WatchFilter {
        kinds: vec![ITEM_CHANGED_KIND.to_owned(), PULL_CHANGED_KIND.to_owned()],
        ..WatchFilter::default()
    })
    .expect("a valid filter");
    log.read_after(None, &filter, 100, false)
        .await
        .expect("a watch log read")
        .events
        .into_iter()
        .map(|event: WatchEvent| {
            let number = event.subject.map_or(0, |subject| subject.number);
            (event.kind, number)
        })
        .collect()
}

/// Events a locked transaction appends reach the watch log only when it commits, in the order
/// appended, after the writes beside them; a rolled back or dropped transaction appends
/// nothing.
pub async fn appended_events_reach_the_watch_log_on_commit_only<D, L, F, Fut>(make: F)
where
    D: ItemDag,
    L: WatchLog,
    F: FnOnce() -> Fut,
    Fut: Future<Output = (D, Arc<L>)>,
{
    let (dag, log) = make().await;
    let log = &*log;
    let events = || {
        vec![
            item_changed(&key(1)),
            pull_changed(&pull_key(2), Some(&key(1))),
        ]
    };
    let expected = vec![
        (ITEM_CHANGED_KIND.to_owned(), 1),
        (PULL_CHANGED_KIND.to_owned(), 2),
    ];

    let mut tx = begin(&dag).await;
    tx.write(insert(full_row(key(1)), []))
        .await
        .expect("an insert");
    tx.append_events(events(), SystemTime::now())
        .await
        .expect("an append");
    assert!(plane_events(log).await.is_empty(), "seen before commit");
    tx.commit().await.expect("commit");
    assert_eq!(plane_events(log).await, expected);
    assert!(read(&dag, &key(1)).await.is_some());

    let mut tx = begin(&dag).await;
    tx.append_events(events(), SystemTime::now())
        .await
        .expect("an append");
    tx.rollback().await.expect("rollback");
    assert_eq!(plane_events(log).await, expected, "a rollback appended");

    {
        let mut tx = begin(&dag).await;
        tx.append_events(events(), SystemTime::now())
            .await
            .expect("an append");
    }
    assert_eq!(plane_events(log).await, expected, "a drop appended");

    let mut tx = begin(&dag).await;
    tx.append_events(Vec::new(), SystemTime::now())
        .await
        .expect("an empty append");
    tx.commit().await.expect("commit");
    assert_eq!(plane_events(log).await, expected);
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

/// The project id of the cases.
fn project() -> ProjectId {
    ProjectId(PROJECT.to_owned())
}

/// A full row of `issue` updated at `seconds` since the Unix epoch, or never.
fn updated_row(issue: u64, seconds: Option<u64>) -> ItemRow {
    let mut row = full_row(key(issue));
    if let Some(tracker) = &mut row.tracker {
        tracker.updated_at =
            seconds.map(|seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds));
    }
    row
}

/// A page read of the project's items.
fn page(filter: ItemFilter, after: Option<ItemCursor>, limit: usize) -> ItemQuery {
    ItemQuery {
        project: project(),
        select: ItemSelect::Page {
            filter,
            after,
            limit,
        },
        incoming: false,
    }
}

/// The read of one item, with its incoming edges when `incoming` is set.
fn one(issue: u64, incoming: bool) -> ItemQuery {
    ItemQuery {
        project: project(),
        select: ItemSelect::One(IssueNumber(issue)),
        incoming,
    }
}

async fn list<D: ItemDag>(dag: &D, query: &ItemQuery) -> Listed<ListedItem> {
    dag.list(query).await.expect("a list read")
}

/// The issue numbers of a list read's rows, in order.
fn issues(listed: &Listed<ListedItem>) -> Vec<u64> {
    listed
        .rows
        .iter()
        .map(|item| item.stored.item.row.key.issue().0)
        .collect()
}

/// The issues of the page `filter` gives, read whole.
async fn filtered<D: ItemDag>(dag: &D, filter: ItemFilter) -> Vec<u64> {
    issues(&list(dag, &page(filter, None, 100)).await)
}

fn node_ref(key: ItemKey, state: ItemState, depth: Depth) -> NodeRef {
    NodeRef { key, state, depth }
}

/// The project reads: the project with its decision tracker's locator and code repositories,
/// paged by id in byte order.
pub async fn projects_list_and_page<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let read = |after: Option<&str>, limit| ProjectQuery {
        after: after.map(|after| ProjectId(after.to_owned())),
        limit,
    };
    let all = dag
        .projects(&read(None, 10))
        .await
        .expect("a projects read");
    assert_eq!(all.rows, [project_view()]);
    assert!(!all.more);
    assert_eq!(all.project, None);
    let first = dag.projects(&read(None, 0)).await.expect("a projects read");
    assert!(first.rows.is_empty());
    assert!(first.more, "a page of none still tells a project follows");
    let before = dag
        .projects(&read(Some("a"), 1))
        .await
        .expect("a projects read");
    assert_eq!(before.rows, [project_view()]);
    assert!(!before.more);
    let after = dag
        .projects(&read(Some(PROJECT), 1))
        .await
        .expect("a projects read");
    assert!(after.rows.is_empty());
    assert!(!after.more);
}

/// A page holds the project's full rows in its tracker repository, newest `tracker_updated_at`
/// first, rows without one last, never a stub or a row of another repository; each row is the
/// stored row with its parent's reference and its linked pull rows.
pub async fn list_returns_full_rows_newest_first_with_edges_and_pulls<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let mut other = full_row(key_in(OTHER, 5));
    other.tracker = updated_row(5, Some(1_000)).tracker;
    seed(
        &dag,
        [
            insert(updated_row(1, Some(100)), []),
            insert(updated_row(2, Some(300)), []),
            insert(updated_row(3, None), []),
            insert(
                updated_row(4, Some(200)),
                [edge(EdgeKind::Parent, key(2)), blocked_by(key(9))],
            ),
            insert(other, []),
        ],
    )
    .await;
    write_pull_alone(
        &dag,
        insert_pull(pull_row(7, "feat/4-x", Some(key(4))), Mark::Now),
    )
    .await
    .expect("a linked pull insert");
    write_pull_alone(
        &dag,
        insert_pull(pull_row(6, "feat/4-y", Some(key(4))), Mark::Now),
    )
    .await
    .expect("a linked pull insert");

    let listed = list(&dag, &page(ItemFilter::default(), None, 10)).await;
    assert_eq!(listed.project, Some(project_view()));
    assert_eq!(issues(&listed), [2, 4, 1, 3]);
    assert!(!listed.more);
    let fourth = &listed.rows[1];
    let mut stored = stored(&dag, &key(4)).await;
    stored.item.children.clear();
    stored.item.blocking.clear();
    assert_eq!(fourth.stored, stored);
    assert_eq!(
        fourth.parent,
        Some(node_ref(key(2), ItemState::Open, Depth::Full))
    );
    assert!(fourth.children.is_empty() && fourth.blocking.is_empty());
    let pulls: Vec<StoredPull> = vec![
        stored_pull(&dag, &pull_key(6)).await,
        stored_pull(&dag, &pull_key(7)).await,
    ];
    assert_eq!(fourth.pulls, pulls);
    assert!(listed.rows[0].pulls.is_empty());

    let second = list(&dag, &one(2, true)).await;
    assert_eq!(issues(&second), [2]);
    assert_eq!(
        second.rows[0].children,
        [node_ref(key(4), ItemState::Open, Depth::Full)]
    );
    assert_eq!(second.rows[0].stored, self::stored(&dag, &key(2)).await);
    let limited = list(&dag, &page(ItemFilter::default(), None, 2)).await;
    assert_eq!(issues(&limited), [2, 4]);
    assert!(limited.more);
}

/// The references of a listed row carry their rows' state and depth: a stub parent, a child
/// and a closed row it blocks; BASIC reads leave the children and blocking out.
pub async fn list_refs_carry_state_and_depth<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let mut main = insert(full_row(key(1)), [edge(EdgeKind::Parent, key(2))]);
    main.stub_states = BTreeMap::from([(key(2), ItemState::Closed)]);
    let blocked = ItemRow {
        state: ItemState::Closed,
        ..full_row(key(4))
    };
    seed(
        &dag,
        [
            main,
            insert(full_row(key(3)), [edge(EdgeKind::Parent, key(1))]),
            insert(blocked, [blocked_by(key(1))]),
        ],
    )
    .await;
    let full = list(&dag, &one(1, true)).await;
    let item = &full.rows[0];
    assert_eq!(
        item.parent,
        Some(node_ref(key(2), ItemState::Closed, Depth::Stub))
    );
    assert_eq!(
        item.children,
        [node_ref(key(3), ItemState::Open, Depth::Full)]
    );
    assert_eq!(
        item.blocking,
        [node_ref(key(4), ItemState::Closed, Depth::Full)]
    );
    let basic = list(&dag, &one(1, false)).await;
    let item = &basic.rows[0];
    assert_eq!(
        item.parent,
        Some(node_ref(key(2), ItemState::Closed, Depth::Stub))
    );
    assert!(item.children.is_empty() && item.blocking.is_empty());
    let stub = list(&dag, &one(2, true)).await;
    assert_eq!(stub.rows[0].stored.item.row.depth, Depth::Stub);
    assert_eq!(
        stub.rows[0].children,
        [node_ref(key(1), ItemState::Open, Depth::Full)]
    );
}

/// Each item filter narrows a page, the filters AND across fields and the values of one OR.
pub async fn list_filters_narrow_and_combine<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    let person = |login: &str, bot| Assignee {
        login: Login(login.to_owned()),
        bot,
    };
    let row = |issue: u64,
               seconds: u64,
               msw_state: Option<&str>,
               state: ItemState,
               kind: NodeKind,
               assignee: Assignee,
               admitted: bool| {
        let mut row = updated_row(issue, Some(seconds));
        row.state = state;
        row.kind = Some(kind);
        row.admitted = admitted;
        if let Some(tracker) = &mut row.tracker {
            tracker.msw_state = msw_state.map(str::to_owned);
            tracker.assignees = vec![assignee];
        }
        row
    };
    let waiting = |mut write: ItemWrite| {
        write.bookkeeping.waiting_since = Mark::Now;
        write
    };
    seed(
        &dag,
        [
            waiting(insert(
                row(
                    1,
                    100,
                    Some("queued"),
                    ItemState::Open,
                    NodeKind::Implementation,
                    person("zmij", false),
                    true,
                ),
                [],
            )),
            insert(
                row(
                    2,
                    200,
                    Some("done"),
                    ItemState::Closed,
                    NodeKind::Plan,
                    person("bee[bot]", true),
                    false,
                ),
                [edge(EdgeKind::Parent, key(1))],
            ),
            waiting(insert(
                row(
                    3,
                    300,
                    None,
                    ItemState::Unknown,
                    NodeKind::Design,
                    person("Alice", false),
                    false,
                ),
                [edge(EdgeKind::Parent, key(1))],
            )),
        ],
    )
    .await;
    let after = |seconds| Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds));
    let cases: Vec<(ItemFilter, Vec<u64>)> = vec![
        (ItemFilter::default(), vec![3, 2, 1]),
        (
            ItemFilter {
                states: vec!["queued".to_owned()],
                ..Default::default()
            },
            vec![1],
        ),
        (
            ItemFilter {
                states: vec!["queued".to_owned(), "done".to_owned()],
                ..Default::default()
            },
            vec![2, 1],
        ),
        (
            ItemFilter {
                open: Some(true),
                ..Default::default()
            },
            vec![3, 1],
        ),
        (
            ItemFilter {
                open: Some(false),
                ..Default::default()
            },
            vec![2],
        ),
        (
            ItemFilter {
                kinds: vec![NodeKind::Plan],
                ..Default::default()
            },
            vec![2],
        ),
        (
            ItemFilter {
                kinds: vec![NodeKind::Plan, NodeKind::Design],
                ..Default::default()
            },
            vec![3, 2],
        ),
        (
            ItemFilter {
                waiting_on: Some("alice".to_owned()),
                ..Default::default()
            },
            vec![3],
        ),
        (
            ItemFilter {
                waiting_on: Some("zmij".to_owned()),
                ..Default::default()
            },
            vec![1],
        ),
        (
            ItemFilter {
                waiting_on: Some("bee[bot]".to_owned()),
                ..Default::default()
            },
            vec![],
        ),
        (
            ItemFilter {
                waiting: Some(true),
                ..Default::default()
            },
            vec![3, 1],
        ),
        (
            ItemFilter {
                waiting: Some(false),
                ..Default::default()
            },
            vec![2],
        ),
        (
            ItemFilter {
                admitted: Some(true),
                ..Default::default()
            },
            vec![1],
        ),
        (
            ItemFilter {
                admitted: Some(false),
                ..Default::default()
            },
            vec![3, 2],
        ),
        (
            ItemFilter {
                parent: Some(IssueNumber(1)),
                ..Default::default()
            },
            vec![3, 2],
        ),
        (
            ItemFilter {
                parent: Some(IssueNumber(2)),
                ..Default::default()
            },
            vec![],
        ),
        (
            ItemFilter {
                updated_after: after(150),
                ..Default::default()
            },
            vec![3, 2],
        ),
        (
            ItemFilter {
                updated_after: after(300),
                ..Default::default()
            },
            vec![],
        ),
        (
            ItemFilter {
                open: Some(true),
                parent: Some(IssueNumber(1)),
                ..Default::default()
            },
            vec![3],
        ),
        (
            ItemFilter {
                kinds: vec![NodeKind::Implementation, NodeKind::Design],
                waiting: Some(true),
                admitted: Some(false),
                ..Default::default()
            },
            vec![3],
        ),
    ];
    for (index, (filter, expected)) in cases.into_iter().enumerate() {
        assert_eq!(filtered(&dag, filter).await, expected, "case {index}");
    }
}

/// Paging a list through its cursors while rows are inserted before, at and after the cursor
/// returns no row twice, and every row that was there throughout.
pub async fn list_pages_repeat_no_row_under_inserts<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(
        &dag,
        [
            insert(updated_row(1, Some(100)), []),
            insert(updated_row(2, Some(200)), []),
            insert(updated_row(3, Some(200)), []),
            insert(updated_row(4, None), []),
            insert(updated_row(5, None), []),
            insert(updated_row(6, Some(50)), []),
        ],
    )
    .await;
    let inserts = [
        updated_row(10, Some(500)),
        updated_row(11, Some(200)),
        updated_row(12, Some(10)),
        updated_row(13, None),
        updated_row(14, Some(150)),
    ];
    let mut inserts = inserts.into_iter();
    let mut seen: Vec<u64> = Vec::new();
    let mut after = None;
    for _ in 0..20 {
        let listed = list(&dag, &page(ItemFilter::default(), after.clone(), 2)).await;
        seen.extend(issues(&listed));
        after = listed.rows.last().map(|item| ItemCursor::of(&item.stored));
        if !listed.more {
            break;
        }
        if let Some(row) = inserts.next() {
            seed(&dag, [insert(row, [])]).await;
        }
    }
    let unique: BTreeSet<u64> = seen.iter().copied().collect();
    assert_eq!(unique.len(), seen.len(), "a row came twice: {seen:?}");
    for issue in [1, 2, 3, 4, 5, 6] {
        assert!(
            unique.contains(&issue),
            "#{issue} was never served: {seen:?}"
        );
    }
    let whole = issues(&list(&dag, &page(ItemFilter::default(), None, 100)).await);
    let mut ordered = seen.clone();
    ordered.retain(|issue| whole.contains(issue));
    let mut expected = whole.clone();
    expected.retain(|issue| seen.contains(issue));
    assert_eq!(ordered, expected, "the pages keep the list's order");
}

/// The pull row of `number` in `repository`, on `branch` and linked to `item`, with `change`
/// applied to its facts.
fn pull_in(
    repository: &str,
    number: u64,
    branch: &str,
    item: Option<ItemKey>,
    change: impl FnOnce(&mut PullFacts),
) -> PullRow {
    let mut facts = pull_facts(branch);
    change(&mut facts);
    PullRow::new(
        PullKey::new(project(), repository, PrNumber(number)),
        facts,
        item,
    )
}

async fn pulls_read<D: ItemDag>(
    dag: &D,
    filter: PullFilter,
    after: Option<PullCursor>,
    limit: usize,
) -> Listed<ListedPull> {
    dag.pulls(&PullQuery {
        project: project(),
        filter,
        after,
        limit,
    })
    .await
    .expect("a pulls read")
}

/// The keys of a pulls read's rows, in order.
fn pull_keys(listed: &Listed<ListedPull>) -> Vec<(String, u64)> {
    listed
        .rows
        .iter()
        .map(|pull| {
            (
                pull.stored.row.key.repository().to_owned(),
                pull.stored.row.key.number().0,
            )
        })
        .collect()
}

fn keys(pairs: &[(&str, u64)]) -> Vec<(String, u64)> {
    pairs
        .iter()
        .map(|(repository, number)| ((*repository).to_owned(), *number))
        .collect()
}

/// Pull pages are ordered newest `updated_at` first, rows without one last, then by
/// repository in byte order and number; each filter narrows them and the filters combine, the
/// item filter naming an issue of the tracker repository only; the cursor pages through them
/// with no row twice.
pub async fn pulls_filter_order_and_page<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    // A full row of the same number outside the tracker repository, with a pull linked to it,
    // which the item filter must not match.
    seed(
        &dag,
        [
            insert(full_row(key(12)), []),
            insert(full_row(key_in(OTHER, 12)), []),
        ],
    )
    .await;
    let at = |seconds| Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds));
    let rows = [
        pull_in(REPO, 1, "feat/12-x", Some(key(12)), |facts| {
            facts.updated_at = at(300)
        }),
        pull_in(REPO, 2, "feat/13-x", None, |facts| {
            facts.updated_at = at(200);
            facts.draft = true;
        }),
        pull_in("o/code", 1, "feat/12-y", Some(key(12)), |facts| {
            facts.updated_at = at(200);
            facts.state = PullState::Closed;
        }),
        pull_in("o/code", 2, "main", None, |facts| facts.updated_at = None),
        pull_in("o/b", 3, "main", None, |facts| facts.updated_at = at(100)),
        pull_in("o/x", 4, "feat/12-z", Some(key_in(OTHER, 12)), |facts| {
            facts.updated_at = None
        }),
    ];
    for row in rows {
        write_pull_alone(&dag, insert_pull(row, Mark::Now))
            .await
            .expect("a pull insert");
    }
    let all = pulls_read(&dag, PullFilter::default(), None, 10).await;
    assert_eq!(all.project, Some(project_view()));
    assert_eq!(
        pull_keys(&all),
        keys(&[
            (REPO, 1),
            ("o/code", 1),
            (REPO, 2),
            ("o/b", 3),
            ("o/code", 2),
            ("o/x", 4)
        ])
    );
    assert_eq!(all.rows[2].stored.row.phase, PullPhase::Draft);
    assert_eq!(all.rows[1].stored.row.phase, PullPhase::Closed);
    // Each linked row comes with its reference, read in the same snapshot.
    assert_eq!(
        all.rows[0].item,
        Some(node_ref(key(12), ItemState::Open, Depth::Full))
    );
    assert_eq!(all.rows[2].item, None);
    let after = |seconds| at(seconds);
    let cases: Vec<(PullFilter, Vec<(&str, u64)>)> = vec![
        (
            PullFilter {
                repositories: vec!["o/code".to_owned()],
                ..Default::default()
            },
            vec![("o/code", 1), ("o/code", 2)],
        ),
        (
            PullFilter {
                repositories: vec!["o/b".to_owned(), REPO.to_owned()],
                ..Default::default()
            },
            vec![(REPO, 1), (REPO, 2), ("o/b", 3)],
        ),
        (
            PullFilter {
                phases: vec![PullPhase::Draft],
                ..Default::default()
            },
            vec![(REPO, 2)],
        ),
        (
            PullFilter {
                phases: vec![PullPhase::Draft, PullPhase::Closed],
                ..Default::default()
            },
            vec![("o/code", 1), (REPO, 2)],
        ),
        (
            PullFilter {
                item: Some(IssueNumber(12)),
                ..Default::default()
            },
            vec![(REPO, 1), ("o/code", 1)],
        ),
        (
            PullFilter {
                item: Some(IssueNumber(13)),
                ..Default::default()
            },
            vec![],
        ),
        (
            PullFilter {
                linked: Some(false),
                ..Default::default()
            },
            vec![(REPO, 2), ("o/b", 3), ("o/code", 2)],
        ),
        (
            PullFilter {
                open: Some(false),
                ..Default::default()
            },
            vec![("o/code", 1)],
        ),
        (
            PullFilter {
                updated_after: after(150),
                ..Default::default()
            },
            vec![(REPO, 1), ("o/code", 1), (REPO, 2)],
        ),
        (
            PullFilter {
                linked: Some(true),
                open: Some(true),
                ..Default::default()
            },
            vec![(REPO, 1), ("o/x", 4)],
        ),
    ];
    for (index, (filter, expected)) in cases.into_iter().enumerate() {
        assert_eq!(
            pull_keys(&pulls_read(&dag, filter, None, 10).await),
            keys(&expected),
            "case {index}"
        );
    }
    let mut seen = Vec::new();
    let mut cursor = None;
    for _ in 0..10 {
        let page = pulls_read(&dag, PullFilter::default(), cursor.clone(), 2).await;
        seen.extend(pull_keys(&page));
        cursor = page.rows.last().map(|pull| PullCursor::of(&pull.stored));
        if !page.more {
            break;
        }
    }
    assert_eq!(seen, pull_keys(&all));
}

/// The lock-free `pull` gives the project and the row exactly as the locked read does, its
/// version and stamps included.
pub async fn lock_free_pull_matches_the_locked_read<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(&dag, [insert(full_row(key(12)), [])]).await;
    let row = pull_row(1, "feat/12-x", Some(key(12)));
    write_pull_alone(&dag, insert_pull(row.clone(), Mark::Now))
        .await
        .expect("a pull insert");
    let mut retitled = row.clone();
    retitled.facts.title = "Retitled".to_owned();
    write_pull_alone(
        &dag,
        update_pull(retitled, RowVersion::FIRST, Mark::Now, Mark::Keep),
    )
    .await
    .expect("a pull update");
    let locked = stored_pull(&dag, &row.key).await;
    let free = dag.pull(&row.key).await.expect("a lock-free pull read");
    assert_eq!(free.project, Some(project_view()));
    assert_eq!(
        free.rows,
        [ListedPull {
            stored: locked,
            item: Some(node_ref(key(12), ItemState::Open, Depth::Full)),
        }]
    );
    assert!(!free.more);
}

/// Every read of an unknown project finds no project and no rows; an absent item or pull of the
/// known project finds the project and no rows.
pub async fn reads_of_an_unknown_project_or_key_find_nothing<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(&dag, [insert(full_row(key(1)), [])]).await;
    write_pull_alone(
        &dag,
        insert_pull(pull_row(1, "feat/1-x", Some(key(1))), Mark::Now),
    )
    .await
    .expect("a pull insert");
    let nowhere = ProjectId("nowhere".to_owned());
    let unknown = |listed_project: Option<ProjectView>, empty: bool, what: &str| {
        assert_eq!(listed_project, None, "{what} found a project");
        assert!(empty, "{what} found rows");
    };
    let items = list(
        &dag,
        &ItemQuery {
            project: nowhere.clone(),
            ..page(ItemFilter::default(), None, 10)
        },
    )
    .await;
    unknown(items.project, items.rows.is_empty(), "list");
    let item = list(
        &dag,
        &ItemQuery {
            project: nowhere.clone(),
            ..one(1, true)
        },
    )
    .await;
    unknown(item.project, item.rows.is_empty(), "one item");
    let pulls = dag
        .pulls(&PullQuery {
            project: nowhere.clone(),
            filter: PullFilter::default(),
            after: None,
            limit: 10,
        })
        .await
        .expect("a pulls read");
    unknown(pulls.project, pulls.rows.is_empty(), "pulls");
    let pull = dag
        .pull(&PullKey::new(nowhere, REPO, PrNumber(1)))
        .await
        .expect("a pull read");
    unknown(pull.project, pull.rows.is_empty(), "pull");

    let absent = list(&dag, &one(99, true)).await;
    assert_eq!(absent.project, Some(project_view()));
    assert!(absent.rows.is_empty());
    let absent = dag.pull(&pull_key(99)).await.expect("a pull read");
    assert_eq!(absent.project, Some(project_view()));
    assert!(absent.rows.is_empty());
}

/// The source item `issue` of `repository`.
fn source(repository: &str, issue: u64) -> SourceItem {
    SourceItem::new(repository, IssueNumber(issue))
}

/// The source items of `key`, read in a locked transaction.
async fn sources_of<D: ItemDag>(dag: &D, key: &ItemKey) -> BTreeSet<SourceItem> {
    let mut tx = begin(dag).await;
    let sources = tx.sources(key).await.expect("a sources read");
    tx.rollback().await.expect("rollback of a read");
    sources
}

/// `add_sources` adds the pairs a full row names and gives how many it added; a second add of
/// the same set adds none, an overlapping one only the new pair, and each spelling of a source
/// is held once.
pub async fn sources_add_once_and_read_back<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(
        &dag,
        [insert(full_row(key(1)), []), insert(full_row(key(2)), [])],
    )
    .await;
    let first = BTreeSet::from([source("up/stream", 3), source("up/stream", 4)]);
    let mut tx = begin(&dag).await;
    assert_eq!(tx.add_sources(&key(1), &first).await.expect("an add"), 2);
    assert_eq!(tx.sources(&key(1)).await.expect("a read"), first);
    tx.commit().await.expect("commit");
    assert_eq!(sources_of(&dag, &key(1)).await, first);
    assert!(sources_of(&dag, &key(2)).await.is_empty());

    let mut tx = begin(&dag).await;
    assert_eq!(tx.add_sources(&key(1), &first).await.expect("an add"), 0);
    let more = BTreeSet::from([source("Up/Stream", 4), source("up/stream", 5)]);
    assert_eq!(tx.add_sources(&key(1), &more).await.expect("an add"), 1);
    tx.commit().await.expect("commit");
    assert_eq!(
        sources_of(&dag, &key(1)).await,
        BTreeSet::from([
            source("up/stream", 3),
            source("up/stream", 4),
            source("up/stream", 5),
        ])
    );
}

/// `add_sources` of a key with no row is `NotFound`, and of a stub `Invalid`; neither writes
/// anything and the transaction goes on.
pub async fn sources_need_a_full_row<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(&dag, [insert(full_row(key(1)), [blocked_by(key(2))])]).await;
    let pairs = BTreeSet::from([source("up/stream", 3)]);
    let mut tx = begin(&dag).await;
    assert_error(
        tx.add_sources(&key(9), &pairs).await,
        "not found",
        is_not_found,
    );
    assert_error(tx.add_sources(&key(2), &pairs).await, "invalid", is_invalid);
    assert_eq!(tx.add_sources(&key(1), &pairs).await.expect("an add"), 1);
    tx.commit().await.expect("commit");
    assert!(sources_of(&dag, &key(9)).await.is_empty());
    assert!(sources_of(&dag, &key(2)).await.is_empty());
    assert_eq!(sources_of(&dag, &key(1)).await, pairs);
}

/// A demoted row that an edge points at keeps its pairs as a stub. The row's deletion, as a
/// stub no edge points at any more or by a demotion nobody points at, deletes them.
pub async fn sources_survive_a_demotion_and_go_with_the_row<D, F, Fut>(make: F)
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
            insert(full_row(key(2)), [blocked_by(key(1))]),
            insert(full_row(key(3)), []),
        ],
    )
    .await;
    let pairs = BTreeSet::from([source("up/stream", 7)]);
    let mut tx = begin(&dag).await;
    for row in [1, 3] {
        tx.add_sources(&key(row), &pairs).await.expect("an add");
    }
    tx.commit().await.expect("commit");

    let demote = |issue| {
        ItemWrite::new(
            key(issue),
            RowWrite::Demote {
                state: ItemState::Closed,
            },
            Some(RowVersion::FIRST),
        )
    };
    seed(&dag, [demote(1)]).await;
    assert_eq!(stored(&dag, &key(1)).await.item.row.depth, Depth::Stub);
    assert_eq!(sources_of(&dag, &key(1)).await, pairs);

    // #2 no longer points at the stub, so it goes, with its pairs.
    let written = seed(
        &dag,
        [
            ItemWrite::new(key(2), RowWrite::Unchanged, Some(RowVersion::FIRST))
                .with_edges(BTreeSet::new()),
        ],
    )
    .await
    .remove(0);
    assert_eq!(written.deleted, BTreeSet::from([key(1)]));
    assert!(sources_of(&dag, &key(1)).await.is_empty());

    // Nobody points at #3, so its demotion deletes it, with its pairs.
    let written = seed(&dag, [demote(3)]).await.remove(0);
    assert_eq!(written.version, None);
    assert!(sources_of(&dag, &key(3)).await.is_empty());

    // A row inserted again under the key starts with no pairs.
    seed(&dag, [insert(full_row(key(3)), [])]).await;
    assert!(sources_of(&dag, &key(3)).await.is_empty());
}

/// A transaction dropped without commit leaves no pairs.
pub async fn dropped_transaction_leaves_no_sources<D, F, Fut>(make: F)
where
    D: ItemDag,
    F: FnOnce() -> Fut,
    Fut: Future<Output = D>,
{
    let dag = make().await;
    seed(&dag, [insert(full_row(key(1)), [])]).await;
    {
        let mut tx = begin(&dag).await;
        tx.add_sources(&key(1), &BTreeSet::from([source("up/stream", 3)]))
            .await
            .expect("an add");
    }
    assert!(sources_of(&dag, &key(1)).await.is_empty());
}
