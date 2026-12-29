//! The work-item DAG's store (design §4.1, §4.3 and §7.1 of #831, §7.3 of #578): the node rows
//! of `mintswarm.item_dag_nodes`, full or stub, the `parent` and `blocked_by` edges of
//! `mintswarm.item_dag_edges`, and the pull rows of `mintswarm.item_dag_pulls`, kept by
//! [`PgItemDag`] in Postgres or by [`MemoryItemDag`] in memory.
//!
//! - **Locked transactions.** Every write runs in a locked transaction an [`ItemDag`] begins,
//!   a [`LockedItems`] handle that the caller commits. In Postgres it is the job queue's
//!   [`LockedTx`](crate::queue::LockedTx), which takes `JOB_QUEUE_LOCK_KEY` before any
//!   statement that reads or writes (D7); in memory, a writer mutex held for the whole
//!   transaction. Reads on the handle see its own writes.
//! - **Lock-free reads.** [`ItemDag::item`] and [`ItemDag::open_blockers`] serve callers
//!   outside a transaction, as do the sweep's two project-wide reads: [`ItemDag::active_set`],
//!   the rows a sweep checks whatever the tracker lists, its stubs reconciled each time, and
//!   [`ItemDag::pull_stamps`], the times and link of every pull row; [`ItemDag::projects`],
//!   [`ItemDag::list`], which also gives a sweep the full rows it compares,
//!   [`ItemDag::pulls`] and [`ItemDag::pull`] serve the Control API's reads. They take no lock
//!   and read the last committed state, each call in one snapshot: in Postgres one
//!   `REPEATABLE READ READ ONLY` transaction, in memory one read of the committed state. Such a
//!   read can be stale once it returns: a caller that writes on its strength reads again under
//!   the lock.
//! - **Pages.** Items are ordered newest `tracker_updated_at` first, rows without one last, and
//!   then by issue number, highest first; pulls newest `updated_at` first, rows without one
//!   last, and then by repository in byte order and number; projects by id in byte order. A
//!   page starts after its keyset cursor, so rows inserted while a client pages are never
//!   served twice. [`ItemFilter::matches`], [`PullFilter::matches`], [`item_after`] and
//!   [`pull_after`] are the rules both stores apply, Postgres in SQL.
//! - **Writes.** [`TrackedItems::write`] applies one [`ItemWrite`]: the row write by
//!   `row_version`, the replacement of the row's outgoing edges, the stubs for absent targets,
//!   the demotion of a full row, and the deletion of every stub no edge points at any more, in
//!   that order and in the same transaction. [`Written`] reports what the write did: the row's
//!   version, the stubs it created, the rows it deleted, and the pull rows whose link it set
//!   (`linked`) or cleared (`unlinked`).
//! - **Watch events.** [`TrackedItems::append_events`] appends watch events in the locked
//!   transaction, so they commit or roll back with its writes. In Postgres it takes the watch
//!   log's `WATCH_LOG_LOCK_KEY` on the transaction's connection, after `JOB_QUEUE_LOCK_KEY`
//!   and under the queue's lock wait, and holds it to the commit; nothing takes the queue's
//!   lock while holding the watch log's. In memory the events wait in the transaction and the
//!   commit appends them to the [`MemoryWatchLog`](crate::watch::MemoryWatchLog) attached by
//!   [`MemoryItemDag::with_watch_log`], before it publishes the state; a rollback, a drop or a
//!   store with no log attached discards them.
//!
//! - **Pull rows.** [`TrackedItems::write_pull`] applies one [`PullWrite`] to
//!   `mintswarm.item_dag_pulls` by `row_version`, and [`TrackedItems::delete_pull`] deletes a
//!   row. A pull row's link names a full node row of its `head_item`: an `Insert` or `Update`
//!   of a full node row links the project's unlinked pull rows whose `head_item` is its issue,
//!   and a demotion clears the links to the row before it becomes a stub or is deleted, each
//!   raising the pull row's version and stamping it. Only the project's tracker repository holds
//!   full rows, so matching `head_item` on the written key's repository is exact.
//!
//! - **Item sources.** [`TrackedItems::add_sources`] adds the source items a full node row's
//!   body names, as [`sources::named_sources`] gives them, to `mintswarm.item_sources`, and
//!   [`TrackedItems::sources`] reads them back. Pairs are only added: one already held is
//!   skipped, and none is removed by a later write. A demotion to a stub keeps them; the row's
//!   deletion, by a demotion nobody points at or as a stub no edge points at any more, deletes
//!   them, as the foreign key's `ON DELETE CASCADE` does.
//!
//! A conflict ([`TrackedItemsError::Conflict`], [`TrackedItemsError::NotFound`]) and a malformed
//! write ([`TrackedItemsError::Invalid`], [`TrackedItemsError::OutOfRange`]) are found before
//! anything is written, and leave the transaction usable. A database error poisons it: its
//! commit rolls back and gives [`TrackedItemsError::Aborted`].
//!
//! [`trigger`] reduces a delivery to the numbers whose `reconcile` jobs it plans, and [`sweep`]
//! plans them for what the tracker lists and the DAG holds, as its first fill and its backstop
//! for missed deliveries.

mod memory;
pub(crate) mod postgres;
pub mod sources;
#[cfg(test)]
mod sources_test;
pub(crate) mod sql;
pub mod sweep;
pub mod trigger;

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId};
use mintswarm_domain::item_dag::pull::{PullKey, PullPhase, PullRow, PullRowWrite, PullState};
use mintswarm_domain::item_dag::{
    Depth, Edge, EdgeKind, ItemKey, ItemRow, ItemState, NodeKind, RowWrite, TrackedItem,
};
use mintswarm_domain::tracker::RepoRole;
use mintswarm_proto::watch::v1::WatchEvent;

use crate::queue::{TxError, TxFailure, Unanswered};
use crate::store::RowVersion;
use sources::SourceItem;

pub use memory::{MemoryItemDag, MemoryLockedItems};
pub use postgres::{PgItemDag, PgLockedItems};

/// A node row as the store reads it: the tracked item with its edges, and the store's
/// bookkeeping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredItem {
    /// The row and its outgoing and incoming edges. `blockers` is sorted by key.
    pub item: TrackedItem,
    /// The row's version.
    pub version: RowVersion,
    /// The settings commit the intake trust and the issue kinds were read at; `None` on a stub.
    pub judged_with: Option<String>,
    /// The role of the setter whose trusted label made the issue eligible by the trust
    /// permission at the judgement `judged_with` records; `None` when the author list or one of
    /// mintswarm's own Apps made it eligible, when that judgement admitted no one by
    /// permission, and on a stub.
    pub admitted_permission: Option<RepoRole>,
    /// Since when the row has been inadmissible while admitted (D3).
    pub inadmissible_since: Option<SystemTime>,
    /// Since when the row's `msw-state` has held its value; `None` on a stub.
    pub msw_state_since: Option<SystemTime>,
    /// Since when a person has been assigned to the row's issue; `None` while none is, and on a
    /// stub.
    pub waiting_since: Option<SystemTime>,
    /// When a write last stamped the row, one that changed nothing included.
    pub reconciled_at: SystemTime,
}

/// How a write sets one of the row's three marks: `inadmissible_since`, `msw_state_since` and
/// `waiting_since`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mark {
    /// As it was; `None` on a new row.
    #[default]
    Keep,
    /// `None`.
    Clear,
    /// The transaction's clock.
    Now,
}

impl Mark {
    /// The mark's name, as the Postgres store binds it.
    fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Clear => "clear",
            Self::Now => "now",
        }
    }
}

/// The bookkeeping a write gives beside the row. An `Insert` or `Update` writes `judged_with`
/// and `admitted_permission` and applies the three marks, an `Unchanged` write writes
/// `judged_with` and `admitted_permission` and keeps every mark whatever it says, and a demotion
/// to a stub clears all of them, as a stub the store creates holds none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bookkeeping {
    /// The settings commit the row was judged with, written as given.
    pub judged_with: Option<String>,
    /// The role that admitted the row by the trust permission, written as given beside
    /// `judged_with`.
    pub admitted_permission: Option<RepoRole>,
    /// How an `Insert` or `Update` changes `inadmissible_since`.
    pub inadmissible_since: Mark,
    /// How an `Insert` or `Update` changes `msw_state_since`.
    pub msw_state_since: Mark,
    /// How an `Insert` or `Update` changes `waiting_since`.
    pub waiting_since: Mark,
}

/// One write of a node row and its outgoing edges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemWrite {
    /// The row written.
    pub key: ItemKey,
    /// The row write, as `diff` gives it.
    pub row: RowWrite,
    /// The version the row is expected at: `None` for an `Insert`, required for any other
    /// write.
    pub expected: Option<RowVersion>,
    /// The row's new outgoing edges, replacing the old ones whole (D6); `None` when they stay.
    /// Every target is in the key's project.
    pub edges: Option<BTreeSet<Edge>>,
    /// The state of each stub the write creates, by key; a stub not named is `unknown`.
    pub stub_states: BTreeMap<ItemKey, ItemState>,
    /// The bookkeeping of an `Insert`, `Update` or `Unchanged` write.
    pub bookkeeping: Bookkeeping,
}

impl ItemWrite {
    /// A write of `row` to `key`, with no edges, stub states or bookkeeping.
    pub fn new(key: ItemKey, row: RowWrite, expected: Option<RowVersion>) -> Self {
        Self {
            key,
            row,
            expected,
            edges: None,
            stub_states: BTreeMap::new(),
            bookkeeping: Bookkeeping::default(),
        }
    }

    /// The write with `edges` as the row's new outgoing edges.
    #[must_use]
    pub fn with_edges(self, edges: BTreeSet<Edge>) -> Self {
        Self {
            edges: Some(edges),
            ..self
        }
    }
}

/// What a write did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Written {
    /// The row's version after the write; `None` when the row was deleted.
    pub version: Option<RowVersion>,
    /// The stubs the write created.
    pub created: BTreeSet<ItemKey>,
    /// The rows the write deleted.
    pub deleted: BTreeSet<ItemKey>,
    /// The pull rows whose link to the row the write set, each raising its version.
    pub linked: BTreeSet<PullKey>,
    /// The pull rows whose link to the row the write cleared, each raising its version.
    pub unlinked: BTreeSet<PullKey>,
}

/// A pull row as the store reads it: the row and the store's bookkeeping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredPull {
    pub row: PullRow,
    /// The row's version.
    pub version: RowVersion,
    /// Since when the row has held its phase.
    pub phase_since: SystemTime,
    /// When the pull request was first seen open and not a draft; `None` until it was.
    pub ready_at: Option<SystemTime>,
    /// When a write last stamped the row, one that changed nothing or only its link included.
    pub reconciled_at: SystemTime,
}

/// A row of a project's active set, as [`ItemDag::active_set`] gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveItem {
    /// The row's key.
    pub key: ItemKey,
    /// Whether the row is full; a stub that blocks an admitted open row is not.
    pub full: bool,
}

/// A pull row's times and link, as [`ItemDag::pull_stamps`] gives them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullStamp {
    /// The row's key.
    pub key: PullKey,
    /// When the tracker last updated the pull request, as the row holds it.
    pub updated_at: Option<SystemTime>,
    /// When the pull request was closed, as the row holds it; `None` while it is open.
    pub closed_at: Option<SystemTime>,
    /// Whether the row is linked to a full node row.
    pub linked: bool,
}

/// A project as the Control API reads it, from `projects`, `project_trackers` and
/// `project_repositories`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectView {
    pub project: ProjectId,
    /// The `locator` of the `project_trackers` row that `projects.decision_tracker` names, as
    /// stored; empty when the project has no decision tracker, or it names no row.
    pub tracker_locator: String,
    /// The code repositories, each with its host and its repository in ASCII lower case, in
    /// byte order.
    pub repositories: Vec<(Host, String)>,
}

impl ProjectView {
    /// The repository the project's full rows are in: the tracker locator in ASCII lower case,
    /// as [`ItemKey::new`] folds it; empty when there is none.
    pub fn tracker_repository(&self) -> String {
        self.tracker_locator.to_ascii_lowercase()
    }
}

/// A page of projects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectQuery {
    /// The last project of the previous page; `None` for the first page.
    pub after: Option<ProjectId>,
    /// The most projects the page holds.
    pub limit: usize,
}

/// A reference to a node row, with its state and depth.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeRef {
    pub key: ItemKey,
    pub state: ItemState,
    pub depth: Depth,
}

/// Which items of a project a [`ItemDag::list`] reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemSelect {
    /// The row of this issue in the project's tracker repository, full or stub.
    One(IssueNumber),
    /// A page of the project's full rows in its tracker repository that `filter` matches.
    Page {
        filter: ItemFilter,
        /// The cursor of the previous page's last row; `None` for the first page.
        after: Option<ItemCursor>,
        /// The most rows the page holds.
        limit: usize,
    },
}

/// A read of a project's items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemQuery {
    pub project: ProjectId,
    pub select: ItemSelect,
    /// Whether each row's `children` and `blocking` are read too.
    pub incoming: bool,
}

/// The filters of an item page: AND across the fields, OR within one; an empty list or `None`
/// matches every row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ItemFilter {
    /// `msw-state` values.
    pub states: Vec<String>,
    /// Whether the state counts as open ([`ItemState::counts_open`]).
    pub open: Option<bool>,
    pub kinds: Vec<NodeKind>,
    /// A person assignee's login, in ASCII lower case, compared case-insensitively.
    pub waiting_on: Option<String>,
    /// Whether a person is assigned (`waiting_since` is set).
    pub waiting: Option<bool>,
    pub admitted: Option<bool>,
    /// The issue the row's `parent` edge points at, in the row's repository.
    pub parent: Option<IssueNumber>,
    /// Only rows whose `tracker_updated_at` is later, compared in whole microseconds.
    pub updated_after: Option<SystemTime>,
}

impl ItemFilter {
    /// Whether `stored` passes every filter.
    pub fn matches(&self, stored: &StoredItem) -> bool {
        let row = &stored.item.row;
        let tracker = row.tracker.as_ref();
        let msw_state = tracker.and_then(|tracker| tracker.msw_state.as_deref());
        (self.states.is_empty()
            || msw_state.is_some_and(|state| self.states.iter().any(|s| s == state)))
            && self.open.is_none_or(|open| row.state.counts_open() == open)
            && (self.kinds.is_empty() || row.kind.is_some_and(|kind| self.kinds.contains(&kind)))
            && self.waiting_on.as_ref().is_none_or(|login| {
                tracker.is_some_and(|tracker| {
                    tracker.assignees.iter().any(|assignee| {
                        !assignee.bot && assignee.login.0.eq_ignore_ascii_case(login)
                    })
                })
            })
            && self
                .waiting
                .is_none_or(|waiting| stored.waiting_since.is_some() == waiting)
            && self
                .admitted
                .is_none_or(|admitted| row.admitted == admitted)
            && self.parent.as_ref().is_none_or(|parent| {
                stored.item.parent.as_ref().is_some_and(|key| {
                    key.repository() == row.key.repository() && key.issue() == parent
                })
            })
            && self.updated_after.is_none_or(|after| {
                tracker
                    .and_then(|tracker| tracker.updated_at)
                    .is_some_and(|at| micros(at) > micros(after))
            })
    }
}

/// Where an item page ends: its last row's sort key and key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemCursor {
    /// `tracker_updated_at` in whole microseconds since the Unix epoch; `None` when unset.
    pub updated_at: Option<i64>,
    pub issue: IssueNumber,
}

impl ItemCursor {
    /// The cursor of `stored`.
    pub fn of(stored: &StoredItem) -> Self {
        Self {
            updated_at: item_updated(stored),
            issue: stored.item.row.key.issue().clone(),
        }
    }
}

/// A page of a project's pull rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullQuery {
    pub project: ProjectId,
    pub filter: PullFilter,
    /// The cursor of the previous page's last row; `None` for the first page.
    pub after: Option<PullCursor>,
    /// The most rows the page holds.
    pub limit: usize,
}

/// The filters of a pull page: AND across the fields, OR within one; an empty list or `None`
/// matches every row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PullFilter {
    /// Code repositories, `owner/name` in ASCII lower case.
    pub repositories: Vec<String>,
    pub phases: Vec<PullPhase>,
    /// The issue number of the node row the pull row is linked to, in the project's tracker
    /// repository.
    pub item: Option<IssueNumber>,
    /// Whether the pull row is linked to a node row.
    pub linked: Option<bool>,
    /// Whether the pull request is open.
    pub open: Option<bool>,
    /// Only rows whose `updated_at` is later, compared in whole microseconds.
    pub updated_after: Option<SystemTime>,
}

impl PullFilter {
    /// Whether `stored` passes every filter, `tracker_repository` being the project's tracker
    /// repository in ASCII lower case (empty when it has none).
    pub fn matches(&self, stored: &StoredPull, tracker_repository: &str) -> bool {
        let row = &stored.row;
        (self.repositories.is_empty()
            || self
                .repositories
                .iter()
                .any(|repository| repository == row.key.repository()))
            && (self.phases.is_empty() || self.phases.contains(&row.phase))
            && self.item.as_ref().is_none_or(|item| {
                row.item.as_ref().is_some_and(|key| {
                    !tracker_repository.is_empty()
                        && key.repository() == tracker_repository
                        && key.issue() == item
                })
            })
            && self
                .linked
                .is_none_or(|linked| row.item.is_some() == linked)
            && self
                .open
                .is_none_or(|open| (row.facts.state == PullState::Open) == open)
            && self.updated_after.is_none_or(|after| {
                row.facts
                    .updated_at
                    .is_some_and(|at| micros(at) > micros(after))
            })
    }
}

/// Where a pull page ends: its last row's sort key and key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullCursor {
    /// `updated_at` in whole microseconds since the Unix epoch; `None` when unset.
    pub updated_at: Option<i64>,
    /// `owner/name` in ASCII lower case.
    pub repository: String,
    pub number: PrNumber,
}

impl PullCursor {
    /// The cursor of `stored`.
    pub fn of(stored: &StoredPull) -> Self {
        Self {
            updated_at: pull_updated(stored),
            repository: stored.row.key.repository().to_owned(),
            number: stored.row.key.number().clone(),
        }
    }
}

/// A node row as a [`ItemDag::list`] reads it: the stored row, with its parent's state and
/// depth, its children and the rows it blocks (each sorted by key, and read only when the query
/// asks for them), and the pull rows linked to it, by repository in byte order and number.
/// Unless the query asks for the incoming edges, the stored row's `children` and `blocking` are
/// empty too.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedItem {
    pub stored: StoredItem,
    pub parent: Option<NodeRef>,
    pub children: Vec<NodeRef>,
    pub blocking: Vec<NodeRef>,
    pub pulls: Vec<StoredPull>,
}

/// A pull row as [`ItemDag::pulls`] and [`ItemDag::pull`] read it: the stored row, with the
/// reference of the node row it is linked to, read in the same snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedPull {
    pub stored: StoredPull,
    pub item: Option<NodeRef>,
}

/// What a lock-free read of the Control API gives: the project, the rows, and whether a page
/// has more rows after them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed<T> {
    /// The project read; `None` for an unknown project, whose `rows` are then empty, and for a
    /// read of projects.
    pub project: Option<ProjectView>,
    pub rows: Vec<T>,
    /// Whether rows follow the page's last; a page reads one row past its limit to tell.
    pub more: bool,
}

impl<T> Listed<T> {
    /// The read of an unknown project.
    fn unknown() -> Self {
        Self {
            project: None,
            rows: Vec::new(),
            more: false,
        }
    }

    /// The page of `project` from `rows`, read with one row past `limit`.
    fn page(project: Option<ProjectView>, mut rows: Vec<T>, limit: usize) -> Self {
        let more = rows.len() > limit;
        rows.truncate(limit);
        Self {
            project,
            rows,
            more,
        }
    }
}

/// `at` in whole microseconds since the Unix epoch, rounded down, as a `timestamptz` keeps it;
/// saturating at the ends of `i64`.
pub fn micros(at: SystemTime) -> i64 {
    match at.duration_since(UNIX_EPOCH) {
        Ok(since) => i64::try_from(since.as_micros()).unwrap_or(i64::MAX),
        Err(before) => {
            let before = before.duration();
            let whole = i64::try_from(before.as_micros()).unwrap_or(i64::MAX);
            let part = i64::from(before.subsec_nanos() % 1_000 != 0);
            whole.saturating_add(part).saturating_neg()
        }
    }
}

/// The sort time of an item: its `tracker_updated_at` in whole microseconds.
fn item_updated(stored: &StoredItem) -> Option<i64> {
    stored
        .item
        .row
        .tracker
        .as_ref()
        .and_then(|tracker| tracker.updated_at)
        .map(micros)
}

/// The sort time of a pull row: its `updated_at` in whole microseconds.
fn pull_updated(stored: &StoredPull) -> Option<i64> {
    stored.row.facts.updated_at.map(micros)
}

/// Newest first, with no time last.
fn newest_first(a: Option<i64>, b: Option<i64>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => b.cmp(&a),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// The item order: `tracker_updated_at DESC NULLS LAST, issue DESC`.
pub fn item_order(a: &StoredItem, b: &StoredItem) -> Ordering {
    newest_first(item_updated(a), item_updated(b))
        .then_with(|| b.item.row.key.issue().cmp(a.item.row.key.issue()))
}

/// Whether `stored` comes after `cursor` in the item order.
pub fn item_after(cursor: &ItemCursor, stored: &StoredItem) -> bool {
    let issue = stored.item.row.key.issue();
    match (cursor.updated_at, item_updated(stored)) {
        (Some(u), Some(t)) => t < u || (t == u && issue < &cursor.issue),
        (Some(_), None) => true,
        (None, Some(_)) => false,
        (None, None) => issue < &cursor.issue,
    }
}

/// The pull order: `updated_at DESC NULLS LAST`, then repository in byte order and number.
pub fn pull_order(a: &StoredPull, b: &StoredPull) -> Ordering {
    newest_first(pull_updated(a), pull_updated(b)).then_with(|| {
        (a.row.key.repository(), a.row.key.number())
            .cmp(&(b.row.key.repository(), b.row.key.number()))
    })
}

/// Whether `stored` comes after `cursor` in the pull order.
pub fn pull_after(cursor: &PullCursor, stored: &StoredPull) -> bool {
    let key = (stored.row.key.repository(), stored.row.key.number());
    let at = (cursor.repository.as_str(), &cursor.number);
    match (cursor.updated_at, pull_updated(stored)) {
        (Some(u), Some(t)) => t < u || (t == u && key > at),
        (Some(_), None) => true,
        (None, Some(_)) => false,
        (None, None) => key > at,
    }
}

/// One write of a pull row.
///
/// An `Insert` stamps `phase_since` now and must say [`Mark::Now`] for it; an `Update` keeps or
/// stamps it, and never clears it. `ready_at` takes any mark. An `Unchanged` write stamps only
/// `reconciled_at` and keeps both marks whatever they say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullWrite {
    /// The row written.
    pub key: PullKey,
    /// The row write, as `pull_diff` gives it.
    pub row: PullRowWrite,
    /// The version the row is expected at: `None` for an `Insert`, required for any other
    /// write.
    pub expected: Option<RowVersion>,
    /// How the write sets `phase_since`.
    pub phase_since: Mark,
    /// How the write sets `ready_at`.
    pub ready_at: Mark,
}

/// Why a [`TrackedItems`] or [`ItemDag`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum TrackedItemsError {
    /// The row is not at the expected version, or an inserted key is already taken; nothing
    /// changed and the transaction stays usable.
    #[error("the row was changed by another transaction, or its key is already taken")]
    Conflict,
    /// No row has the key the write expects; nothing changed and the transaction stays usable.
    #[error("no row has the key")]
    NotFound,
    /// The write is malformed; nothing changed and the transaction stays usable.
    #[error("the write is malformed: {0}")]
    Invalid(String),
    /// The lock wait ran out (SQLSTATE `55P03`); the call can be retried.
    #[error("the job queue's lock was not granted in time")]
    Lock(#[source] tokio_postgres::Error),
    /// The database refused a statement, or the connection failed.
    #[error("the work-item DAG's database failed")]
    Postgres(#[source] tokio_postgres::Error),
    /// No connection could be taken from the pool.
    #[error("no connection to the work-item DAG's database")]
    Pool(#[source] deadpool_postgres::PoolError),
    /// The database did not answer in time, or did not answer the commit, which may have
    /// happened.
    #[error(transparent)]
    Unanswered(Unanswered),
    /// A value is out of the store's or the domain's range.
    #[error("a work-item DAG value is out of range: {0}")]
    OutOfRange(String),
    /// An earlier database error aborted the transaction, which was rolled back.
    #[error("the transaction was aborted by an earlier error and is rolled back")]
    Aborted,
}

impl TrackedItemsError {
    /// Whether the call may succeed when retried as it is: true for [`Self::Lock`] only.
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Lock(_))
    }

    /// Whether the error aborts a Postgres transaction.
    fn poisons(&self) -> bool {
        matches!(
            self,
            Self::Lock(_) | Self::Postgres(_) | Self::Pool(_) | Self::Unanswered(_)
        )
    }
}

impl From<TxError> for TrackedItemsError {
    fn from(error: TxError) -> Self {
        match error {
            TxError::Pool(error) => Self::Pool(error),
            TxError::Postgres(error) => Self::Postgres(error),
            TxError::Lock(error) => Self::Lock(error),
            TxError::Unanswered(error) => Self::Unanswered(error),
            error @ TxError::LogId(_) => Self::OutOfRange(error.to_string()),
        }
    }
}

impl TxFailure for TrackedItemsError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Postgres(error) | Self::Lock(error) => error.code().is_some(),
            Self::Pool(_) | Self::Unanswered(_) => false,
            _ => true,
        }
    }
}

/// Reads and writes of the work-item DAG inside one locked transaction.
pub trait TrackedItems: Send {
    /// The row with `key`, full or stub, with its edges and bookkeeping, or `None` when no row
    /// has the key.
    fn item(
        &mut self,
        key: &ItemKey,
    ) -> impl Future<Output = Result<Option<StoredItem>, TrackedItemsError>> + Send;

    /// How many of the row's blockers count as open (`open` or `unknown`), plus its
    /// `unread_blockers`; `None` when no row has the key.
    fn open_blockers(
        &mut self,
        key: &ItemKey,
    ) -> impl Future<Output = Result<Option<u64>, TrackedItemsError>> + Send;

    /// Applies `write`: see the module documentation and [`ItemWrite`].
    fn write(
        &mut self,
        write: ItemWrite,
    ) -> impl Future<Output = Result<Written, TrackedItemsError>> + Send;

    /// The pull row with `key`, or `None` when no row has the key.
    fn pull(
        &mut self,
        key: &PullKey,
    ) -> impl Future<Output = Result<Option<StoredPull>, TrackedItemsError>> + Send;

    /// Applies `write` by version and gives the row's version after it. A link to a key that is
    /// not a full row in the transaction is [`TrackedItemsError::Invalid`].
    fn write_pull(
        &mut self,
        write: PullWrite,
    ) -> impl Future<Output = Result<RowVersion, TrackedItemsError>> + Send;

    /// Deletes the pull row with `key`, and gives whether a row went.
    fn delete_pull(
        &mut self,
        key: &PullKey,
    ) -> impl Future<Output = Result<bool, TrackedItemsError>> + Send;

    /// Appends `events`, in order and stamped `at`, to the watch log in this transaction, so
    /// they are committed or rolled back with its writes: see the module documentation. An
    /// empty list sends nothing and takes no lock.
    fn append_events(
        &mut self,
        events: Vec<WatchEvent>,
        at: SystemTime,
    ) -> impl Future<Output = Result<(), TrackedItemsError>> + Send;

    /// Adds `sources` as source items the full row of `key` names, and gives how many pairs it
    /// added: a pair already held is skipped. A key with no row is
    /// [`TrackedItemsError::NotFound`] and a stub is [`TrackedItemsError::Invalid`], both found
    /// before anything is written.
    fn add_sources(
        &mut self,
        key: &ItemKey,
        sources: &BTreeSet<SourceItem>,
    ) -> impl Future<Output = Result<u64, TrackedItemsError>> + Send;

    /// The source items recorded for the row of `key`; empty when it has none, or no row.
    fn sources(
        &mut self,
        key: &ItemKey,
    ) -> impl Future<Output = Result<BTreeSet<SourceItem>, TrackedItemsError>> + Send;
}

/// A locked transaction of an [`ItemDag`]. Dropping it without [`commit`](Self::commit) rolls
/// it back.
pub trait LockedItems: TrackedItems {
    /// Commits the transaction's writes and releases the lock.
    fn commit(self) -> impl Future<Output = Result<(), TrackedItemsError>> + Send;

    /// Rolls the transaction's writes back and releases the lock.
    fn rollback(self) -> impl Future<Output = Result<(), TrackedItemsError>> + Send;
}

/// A store of the work-item DAG: the source of locked transactions, and the lock-free reads.
pub trait ItemDag: Send + Sync {
    /// The store's locked transaction.
    type Locked: LockedItems;

    /// Begins a locked transaction, waiting for the lock.
    fn begin(&self) -> impl Future<Output = Result<Self::Locked, TrackedItemsError>> + Send;

    /// [`TrackedItems::item`] over the last committed state, without the lock.
    fn item(
        &self,
        key: &ItemKey,
    ) -> impl Future<Output = Result<Option<StoredItem>, TrackedItemsError>> + Send;

    /// [`TrackedItems::open_blockers`] over the last committed state, without the lock.
    fn open_blockers(
        &self,
        key: &ItemKey,
    ) -> impl Future<Output = Result<Option<u64>, TrackedItemsError>> + Send;

    /// The active set of `project` over the last committed state, without the lock: every row
    /// with `admitted` or `admissible` set, and every stub that a row admitted and in state
    /// `open` names as its `blocked_by` target, each once, sorted by key.
    fn active_set(
        &self,
        project: &ProjectId,
    ) -> impl Future<Output = Result<Vec<ActiveItem>, TrackedItemsError>> + Send;

    /// Every pull row of `project` with its times and link, over the last committed state,
    /// without the lock, sorted by key.
    fn pull_stamps(
        &self,
        project: &ProjectId,
    ) -> impl Future<Output = Result<Vec<PullStamp>, TrackedItemsError>> + Send;

    /// A page of projects, in one snapshot.
    fn projects(
        &self,
        query: &ProjectQuery,
    ) -> impl Future<Output = Result<Listed<ProjectView>, TrackedItemsError>> + Send;

    /// The project and its items `query` selects, with their references and linked pull rows,
    /// in one snapshot.
    fn list(
        &self,
        query: &ItemQuery,
    ) -> impl Future<Output = Result<Listed<ListedItem>, TrackedItemsError>> + Send;

    /// The project and a page of its pull rows, each with the reference of its linked row, in
    /// one snapshot.
    fn pulls(
        &self,
        query: &PullQuery,
    ) -> impl Future<Output = Result<Listed<ListedPull>, TrackedItemsError>> + Send;

    /// The key's project and its pull row, at most one, as [`TrackedItems::pull`] reads it, with
    /// the reference of its linked row, in one snapshot.
    fn pull(
        &self,
        key: &PullKey,
    ) -> impl Future<Output = Result<Listed<ListedPull>, TrackedItemsError>> + Send;
}

/// The B17 rule over a read item: its blockers whose state counts as open, plus the blockers
/// its read could not list.
fn open_blockers_of(item: &TrackedItem) -> u64 {
    let listed = item
        .blockers
        .iter()
        .filter(|blocker| blocker.state.counts_open())
        .count();
    u64::try_from(listed)
        .unwrap_or(u64::MAX)
        .saturating_add(item.row.unread_blockers)
}

/// `item`'s outgoing and incoming edges set from `outgoing` (each target with its state and
/// depth) and `incoming` (each source with the edge's kind), with the blockers sorted by key.
fn with_edges(
    row: ItemRow,
    outgoing: impl IntoIterator<Item = (EdgeKind, ItemKey, ItemState, Depth)>,
    incoming: impl IntoIterator<Item = (EdgeKind, ItemKey)>,
) -> TrackedItem {
    let mut item = TrackedItem {
        row,
        parent: None,
        blockers: Vec::new(),
        children: BTreeSet::new(),
        blocking: BTreeSet::new(),
    };
    for (kind, key, state, depth) in outgoing {
        match kind {
            EdgeKind::Parent => item.parent = Some(key),
            EdgeKind::BlockedBy => {
                item.blockers
                    .push(mintswarm_domain::item_dag::Blocker { key, state, depth })
            }
        }
    }
    item.blockers.sort_by(|a, b| a.key.cmp(&b.key));
    for (kind, key) in incoming {
        match kind {
            EdgeKind::Parent => item.children.insert(key),
            EdgeKind::BlockedBy => item.blocking.insert(key),
        };
    }
    item
}

/// The stub row of `key` in `state`: no issue type, kind, labels or provenance, no unread
/// blockers, and neither admissible nor admitted.
fn stub_row(key: ItemKey, state: ItemState) -> ItemRow {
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

/// A `u64` issue number as a `bigint`.
fn issue_bigint(key: &ItemKey) -> Result<i64, TrackedItemsError> {
    i64::try_from(key.issue().0)
        .map_err(|_| TrackedItemsError::OutOfRange(format!("issue {}", key.issue().0)))
}

/// A `u64` count of unread blockers as an `integer`.
fn unread_integer(unread: u64) -> Result<i32, TrackedItemsError> {
    i32::try_from(unread)
        .map_err(|_| TrackedItemsError::OutOfRange(format!("unread_blockers {unread}")))
}

/// The row an `Insert` or `Update` writes.
fn written_row(write: &ItemWrite) -> Option<&ItemRow> {
    match &write.row {
        RowWrite::Insert(row) | RowWrite::Update(row) => Some(row),
        RowWrite::Unchanged | RowWrite::Demote { .. } => None,
    }
}

/// Checks the parts of `write` that need no stored row, as both stores do before writing
/// anything:
///
/// - an `Insert` carries no expected version, and every other write carries one;
/// - an `Insert` or `Update` row has the write's key;
/// - a stub row, or a demotion, is given no edges;
/// - every edge target is in the key's project, and at most one edge is a `parent` edge;
/// - every issue number fits a `bigint` and the unread count an `integer`
///   ([`TrackedItemsError::OutOfRange`]).
///
/// An `Update` that turns a full row into a stub, and edges given to a stored stub, need the
/// stored row, so each store checks them once it has read it.
fn check(write: &ItemWrite) -> Result<(), TrackedItemsError> {
    let invalid = |why: &str| Err(TrackedItemsError::Invalid(why.to_owned()));
    match (&write.row, write.expected) {
        (RowWrite::Insert(_), Some(_)) => return invalid("an insert expects no version"),
        (RowWrite::Insert(_), None) => {}
        (_, None) => return invalid("a write of a stored row needs its expected version"),
        (_, Some(_)) => {}
    }
    let has_edges = write.edges.as_ref().is_some_and(|edges| !edges.is_empty());
    if let Some(row) = written_row(write) {
        if row.key != write.key {
            return invalid("the row's key is not the write's key");
        }
        if row.depth == Depth::Stub && has_edges {
            return invalid("a stub has no edges of its own");
        }
        unread_integer(row.unread_blockers)?;
    }
    if matches!(write.row, RowWrite::Demote { .. }) && has_edges {
        return invalid("a demoted row keeps no edges");
    }
    issue_bigint(&write.key)?;
    if let Some(edges) = &write.edges {
        if edges
            .iter()
            .any(|edge| edge.to.project() != write.key.project())
        {
            return invalid("an edge points into another project");
        }
        if edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Parent)
            .count()
            > 1
        {
            return invalid("a row has at most one parent");
        }
        for edge in edges {
            issue_bigint(&edge.to)?;
        }
    }
    Ok(())
}

/// Checks `write` against the stored row's depth: an `Update` must not turn a full row into a
/// stub (that is a `Demote`), and a row that stays a stub gets no edges.
fn check_against(write: &ItemWrite, stored: Depth) -> Result<(), TrackedItemsError> {
    let has_edges = write.edges.as_ref().is_some_and(|edges| !edges.is_empty());
    match &write.row {
        RowWrite::Update(row) if stored == Depth::Full && row.depth == Depth::Stub => Err(
            TrackedItemsError::Invalid("an update does not demote a full row".to_owned()),
        ),
        RowWrite::Unchanged if stored == Depth::Stub && has_edges => Err(
            TrackedItemsError::Invalid("a stub has no edges of its own".to_owned()),
        ),
        _ => Ok(()),
    }
}

/// Checks the numbers of an [`TrackedItems::add_sources`] call before anything is read: the
/// key's and every source's issue fit a `bigint` ([`TrackedItemsError::OutOfRange`]).
fn check_sources(key: &ItemKey, sources: &BTreeSet<SourceItem>) -> Result<(), TrackedItemsError> {
    issue_bigint(key)?;
    for source in sources {
        number_bigint("source issue", source.issue().0)?;
    }
    Ok(())
}

/// The depth a stored row needs for [`TrackedItems::add_sources`]: a stub is
/// [`TrackedItemsError::Invalid`].
fn check_sources_depth(depth: Depth) -> Result<(), TrackedItemsError> {
    match depth {
        Depth::Full => Ok(()),
        Depth::Stub => Err(TrackedItemsError::Invalid(
            "only a full row names source items".to_owned(),
        )),
    }
}

/// The row an `Insert` or `Update` of a pull row writes.
fn written_pull(write: &PullWrite) -> Option<&PullRow> {
    match &write.row {
        PullRowWrite::Insert(row) | PullRowWrite::Update(row) => Some(row),
        PullRowWrite::Unchanged => None,
    }
}

/// A `u64` number as a `bigint`.
fn number_bigint(what: &str, number: u64) -> Result<i64, TrackedItemsError> {
    i64::try_from(number).map_err(|_| TrackedItemsError::OutOfRange(format!("{what} {number}")))
}

/// Checks the parts of a pull row `write` that need no stored row, as both stores do before
/// writing anything:
///
/// - an `Insert` carries no expected version and stamps `phase_since`, and every other write
///   carries one and never clears `phase_since`;
/// - an `Insert` or `Update` row has the write's key, and a link in the key's project that names
///   the row's `head_item`;
/// - every number fits a `bigint` ([`TrackedItemsError::OutOfRange`]).
///
/// Whether the link names a full row needs the node rows, so each store checks it.
fn check_pull(write: &PullWrite) -> Result<(), TrackedItemsError> {
    let invalid = |why: &str| Err(TrackedItemsError::Invalid(why.to_owned()));
    match (&write.row, write.expected) {
        (PullRowWrite::Insert(_), Some(_)) => return invalid("an insert expects no version"),
        (PullRowWrite::Insert(_), None) if write.phase_since != Mark::Now => {
            return invalid("an insert stamps phase_since");
        }
        (PullRowWrite::Insert(_), None) => {}
        (_, None) => return invalid("a write of a stored row needs its expected version"),
        (_, Some(_)) => {}
    }
    if write.phase_since == Mark::Clear {
        return invalid("phase_since is never cleared");
    }
    number_bigint("pull", write.key.number().0)?;
    if let Some(row) = written_pull(write) {
        if row.key != write.key {
            return invalid("the row's key is not the write's key");
        }
        if let Some(head_item) = &row.head_item {
            number_bigint("head_item", head_item.0)?;
        }
        if let Some(item) = &row.item {
            if item.project() != write.key.project() {
                return invalid("a link points into another project");
            }
            if row.head_item.as_ref() != Some(item.issue()) {
                return invalid("a link names another issue than the head item");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use mintswarm_domain::item_dag::pull::{PullFacts, PullRow};
    use mintswarm_domain::item_dag::{Edge, TrackerFields};
    use mintswarm_domain::tracker::{Assignee, Login};

    use super::*;

    fn key(project: &str, issue: u64) -> ItemKey {
        ItemKey::new(ProjectId(project.to_owned()), "o/r", IssueNumber(issue))
    }

    fn full(key: ItemKey) -> ItemRow {
        ItemRow {
            depth: Depth::Full,
            ..stub_row(key, ItemState::Open)
        }
    }

    fn edge(kind: EdgeKind, to: ItemKey) -> Edge {
        Edge { kind, to }
    }

    fn invalid(write: &ItemWrite) -> bool {
        matches!(check(write), Err(TrackedItemsError::Invalid(_)))
    }

    #[test]
    fn a_well_formed_write_passes() {
        let write = ItemWrite::new(key("p", 1), RowWrite::Insert(full(key("p", 1))), None)
            .with_edges(BTreeSet::from([
                edge(EdgeKind::Parent, key("p", 2)),
                edge(EdgeKind::BlockedBy, key("p", 3)),
            ]));
        assert!(check(&write).is_ok());
        let demote = ItemWrite::new(
            key("p", 1),
            RowWrite::Demote {
                state: ItemState::Closed,
            },
            Some(RowVersion::FIRST),
        );
        assert!(check(&demote).is_ok());
    }

    #[test]
    fn versions_must_match_the_write() {
        let insert = ItemWrite::new(
            key("p", 1),
            RowWrite::Insert(full(key("p", 1))),
            Some(RowVersion::FIRST),
        );
        assert!(invalid(&insert));
        let update = ItemWrite::new(key("p", 1), RowWrite::Update(full(key("p", 1))), None);
        assert!(invalid(&update));
        let unchanged = ItemWrite::new(key("p", 1), RowWrite::Unchanged, None);
        assert!(invalid(&unchanged));
    }

    #[test]
    fn malformed_rows_and_edges_are_invalid() {
        let wrong_key = ItemWrite::new(key("p", 1), RowWrite::Insert(full(key("p", 2))), None);
        assert!(invalid(&wrong_key));
        let stub_with_edges = ItemWrite::new(
            key("p", 1),
            RowWrite::Insert(stub_row(key("p", 1), ItemState::Open)),
            None,
        )
        .with_edges(BTreeSet::from([edge(EdgeKind::BlockedBy, key("p", 2))]));
        assert!(invalid(&stub_with_edges));
        let other_project = ItemWrite::new(key("p", 1), RowWrite::Insert(full(key("p", 1))), None)
            .with_edges(BTreeSet::from([edge(EdgeKind::BlockedBy, key("q", 2))]));
        assert!(invalid(&other_project));
        let two_parents = ItemWrite::new(key("p", 1), RowWrite::Insert(full(key("p", 1))), None)
            .with_edges(BTreeSet::from([
                edge(EdgeKind::Parent, key("p", 2)),
                edge(EdgeKind::Parent, key("p", 3)),
            ]));
        assert!(invalid(&two_parents));
        let demote_with_edges = ItemWrite::new(
            key("p", 1),
            RowWrite::Demote {
                state: ItemState::Open,
            },
            Some(RowVersion::FIRST),
        )
        .with_edges(BTreeSet::from([edge(EdgeKind::BlockedBy, key("p", 2))]));
        assert!(invalid(&demote_with_edges));
    }

    #[test]
    fn numbers_out_of_range_are_refused() {
        let big = key("p", u64::MAX);
        let write = ItemWrite::new(big.clone(), RowWrite::Insert(full(big)), None);
        assert!(matches!(
            check(&write),
            Err(TrackedItemsError::OutOfRange(_))
        ));
        let mut row = full(key("p", 1));
        row.unread_blockers = u64::from(u32::MAX);
        let write = ItemWrite::new(key("p", 1), RowWrite::Insert(row), None);
        assert!(matches!(
            check(&write),
            Err(TrackedItemsError::OutOfRange(_))
        ));
    }

    #[test]
    fn stored_depth_refuses_demoting_updates_and_stub_edges() {
        let update = ItemWrite::new(
            key("p", 1),
            RowWrite::Update(stub_row(key("p", 1), ItemState::Open)),
            Some(RowVersion::FIRST),
        );
        assert!(check_against(&update, Depth::Full).is_err());
        assert!(check_against(&update, Depth::Stub).is_ok());
        let edges = ItemWrite::new(key("p", 1), RowWrite::Unchanged, Some(RowVersion::FIRST))
            .with_edges(BTreeSet::from([edge(EdgeKind::BlockedBy, key("p", 2))]));
        assert!(check_against(&edges, Depth::Stub).is_err());
        assert!(check_against(&edges, Depth::Full).is_ok());
    }

    #[test]
    fn open_blockers_count_open_and_unknown_plus_unread() {
        let mut row = full(key("p", 1));
        row.unread_blockers = 2;
        let outgoing = [
            ItemState::Open,
            ItemState::Closed,
            ItemState::Gone,
            ItemState::Unknown,
        ]
        .into_iter()
        .zip(2..)
        .map(|(state, issue)| (EdgeKind::BlockedBy, key("p", issue), state, Depth::Stub));
        let item = with_edges(row, outgoing, []);
        assert_eq!(open_blockers_of(&item), 4);
    }

    fn at(micros: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_micros(micros)
    }

    /// A full row of `issue` in state `state`, with `msw_state`, assignees, and an update time.
    fn listed(issue: u64, updated: Option<SystemTime>) -> StoredItem {
        let mut row = full(key("p", issue));
        row.kind = Some(NodeKind::Implementation);
        row.tracker = Some(TrackerFields {
            title: "t".to_owned(),
            short_title: None,
            msw_state: Some("queued".to_owned()),
            assignees: vec![
                Assignee {
                    login: Login("Alice".to_owned()),
                    bot: false,
                },
                Assignee {
                    login: Login("bee[bot]".to_owned()),
                    bot: true,
                },
            ],
            updated_at: updated,
            closed_at: None,
        });
        StoredItem {
            item: with_edges(row, [], []),
            version: RowVersion::FIRST,
            judged_with: None,
            admitted_permission: None,
            inadmissible_since: None,
            msw_state_since: None,
            waiting_since: Some(at(1)),
            reconciled_at: at(2),
        }
    }

    #[test]
    fn item_filter_narrows_by_each_field_and_combines() {
        let item = listed(1, Some(at(10)));
        let mut parented = listed(2, Some(at(10)));
        parented.item.parent = Some(key("p", 9));
        let pass = |filter: ItemFilter, stored: &StoredItem| filter.matches(stored);
        assert!(pass(ItemFilter::default(), &item));
        let cases: [(ItemFilter, bool); 18] = [
            (
                ItemFilter {
                    states: vec!["queued".to_owned()],
                    ..Default::default()
                },
                true,
            ),
            (
                ItemFilter {
                    states: vec!["done".to_owned()],
                    ..Default::default()
                },
                false,
            ),
            (
                ItemFilter {
                    states: vec!["done".to_owned(), "queued".to_owned()],
                    ..Default::default()
                },
                true,
            ),
            (
                ItemFilter {
                    open: Some(true),
                    ..Default::default()
                },
                true,
            ),
            (
                ItemFilter {
                    open: Some(false),
                    ..Default::default()
                },
                false,
            ),
            (
                ItemFilter {
                    kinds: vec![NodeKind::Implementation],
                    ..Default::default()
                },
                true,
            ),
            (
                ItemFilter {
                    kinds: vec![NodeKind::Plan],
                    ..Default::default()
                },
                false,
            ),
            (
                ItemFilter {
                    kinds: vec![NodeKind::Plan, NodeKind::Implementation],
                    ..Default::default()
                },
                true,
            ),
            (
                ItemFilter {
                    waiting_on: Some("alice".to_owned()),
                    ..Default::default()
                },
                true,
            ),
            (
                ItemFilter {
                    waiting_on: Some("ALICE".to_owned()),
                    ..Default::default()
                },
                true,
            ),
            (
                ItemFilter {
                    waiting_on: Some("bee[bot]".to_owned()),
                    ..Default::default()
                },
                false,
            ),
            (
                ItemFilter {
                    waiting: Some(true),
                    ..Default::default()
                },
                true,
            ),
            (
                ItemFilter {
                    waiting: Some(false),
                    ..Default::default()
                },
                false,
            ),
            (
                ItemFilter {
                    admitted: Some(false),
                    ..Default::default()
                },
                true,
            ),
            (
                ItemFilter {
                    admitted: Some(true),
                    ..Default::default()
                },
                false,
            ),
            (
                ItemFilter {
                    updated_after: Some(at(9)),
                    ..Default::default()
                },
                true,
            ),
            (
                ItemFilter {
                    updated_after: Some(at(10)),
                    ..Default::default()
                },
                false,
            ),
            (
                ItemFilter {
                    open: Some(true),
                    admitted: Some(true),
                    ..Default::default()
                },
                false,
            ),
        ];
        for (index, (filter, expected)) in cases.into_iter().enumerate() {
            assert_eq!(pass(filter, &item), expected, "case {index}");
        }
        let parent = |issue| ItemFilter {
            parent: Some(IssueNumber(issue)),
            ..Default::default()
        };
        assert!(pass(parent(9), &parented));
        assert!(!pass(parent(8), &parented));
        assert!(!pass(parent(9), &item));
        // A time below a microsecond is cut off before comparing.
        let nanos = UNIX_EPOCH + Duration::from_nanos(10_500);
        let after = ItemFilter {
            updated_after: Some(nanos),
            ..Default::default()
        };
        assert!(!pass(after, &item));
    }

    fn pull(repository: &str, number: u64, updated: Option<SystemTime>) -> StoredPull {
        let facts = PullFacts {
            title: "p".to_owned(),
            head_branch: "feat/1-x".to_owned(),
            head_sha: "0".repeat(40),
            state: PullState::Open,
            draft: false,
            requested_reviewers: Vec::new(),
            requested_teams: Vec::new(),
            approved_by: Vec::new(),
            changes_requested_by: Vec::new(),
            created_at: None,
            updated_at: updated,
            merged_at: None,
            closed_at: None,
        };
        StoredPull {
            row: PullRow::new(
                PullKey::new(ProjectId("p".to_owned()), repository, PrNumber(number)),
                facts,
                None,
            ),
            version: RowVersion::FIRST,
            phase_since: at(1),
            ready_at: None,
            reconciled_at: at(1),
        }
    }

    #[test]
    fn pull_filter_narrows_by_each_field_and_combines() {
        let unlinked = pull("o/r", 1, Some(at(10)));
        let mut linked = pull("o/code", 2, Some(at(10)));
        linked.row.item = Some(key("p", 1));
        let pass = |filter: PullFilter, stored: &StoredPull| filter.matches(stored, "o/r");
        let repositories = |names: &[&str]| PullFilter {
            repositories: names.iter().map(|name| (*name).to_owned()).collect(),
            ..Default::default()
        };
        assert!(pass(PullFilter::default(), &unlinked));
        assert!(pass(repositories(&["o/r"]), &unlinked));
        assert!(!pass(repositories(&["o/code"]), &unlinked));
        assert!(pass(repositories(&["o/code", "o/r"]), &unlinked));
        let phases = |phases: Vec<PullPhase>| PullFilter {
            phases,
            ..Default::default()
        };
        assert!(pass(phases(vec![PullPhase::Ready]), &unlinked));
        assert!(!pass(phases(vec![PullPhase::Draft]), &unlinked));
        assert!(pass(
            phases(vec![PullPhase::Draft, PullPhase::Ready]),
            &unlinked
        ));
        let item = |issue| PullFilter {
            item: Some(IssueNumber(issue)),
            ..Default::default()
        };
        assert!(pass(item(1), &linked));
        assert!(!pass(item(2), &linked));
        assert!(!pass(item(1), &unlinked));
        // The item is in the tracker repository: a link elsewhere with the number is no match.
        assert!(!item(1).matches(&linked, "o/other"));
        assert!(!item(1).matches(&linked, ""));
        let mut elsewhere = linked.clone();
        elsewhere.row.item = Some(ItemKey::new(
            ProjectId("p".to_owned()),
            "o/other",
            IssueNumber(1),
        ));
        assert!(!pass(item(1), &elsewhere));
        let linked_filter = |linked| PullFilter {
            linked: Some(linked),
            ..Default::default()
        };
        assert!(pass(linked_filter(true), &linked));
        assert!(!pass(linked_filter(true), &unlinked));
        assert!(pass(linked_filter(false), &unlinked));
        let open = |open| PullFilter {
            open: Some(open),
            ..Default::default()
        };
        assert!(pass(open(true), &unlinked));
        assert!(!pass(open(false), &unlinked));
        let after = |micros| PullFilter {
            updated_after: Some(at(micros)),
            ..Default::default()
        };
        assert!(pass(after(9), &unlinked));
        assert!(!pass(after(10), &unlinked));
        let both = PullFilter {
            linked: Some(true),
            open: Some(true),
            ..Default::default()
        };
        assert!(pass(both.clone(), &linked));
        assert!(!pass(both, &unlinked));
    }

    #[test]
    fn item_keyset_orders_newest_first_then_issue_down_with_no_time_last() {
        let mut rows = [
            listed(1, None),
            listed(2, Some(at(5))),
            listed(3, Some(at(7))),
            listed(4, Some(at(5))),
            listed(5, None),
        ];
        rows.sort_by(item_order);
        let issues: Vec<u64> = rows.iter().map(|row| row.item.row.key.issue().0).collect();
        assert_eq!(issues, [3, 4, 2, 5, 1]);
        // Each row comes after every earlier row's cursor, and after no later one's.
        for (index, row) in rows.iter().enumerate() {
            for (other, earlier) in rows.iter().enumerate() {
                assert_eq!(
                    item_after(&ItemCursor::of(earlier), row),
                    other < index,
                    "row {index} after cursor {other}"
                );
            }
        }
        // A tie on the time is broken by the issue, highest first.
        let tie = ItemCursor {
            updated_at: Some(5),
            issue: IssueNumber(4),
        };
        assert!(item_after(&tie, &listed(2, Some(at(5)))));
        assert!(!item_after(&tie, &listed(6, Some(at(5)))));
        // A cursor without a time is among the rows without one.
        let untimed = ItemCursor {
            updated_at: None,
            issue: IssueNumber(5),
        };
        assert!(item_after(&untimed, &listed(1, None)));
        assert!(!item_after(&untimed, &listed(1, Some(at(1)))));
    }

    #[test]
    fn pull_keyset_orders_newest_first_then_repository_bytes_and_number() {
        let mut rows = [
            pull("o/r", 2, Some(at(5))),
            pull("o/R2", 1, None),
            pull("o/a", 9, Some(at(5))),
            pull("o/r", 1, Some(at(5))),
            pull("o/r", 3, Some(at(8))),
            pull("o/b", 1, None),
        ];
        rows.sort_by(pull_order);
        let keys: Vec<(String, u64)> = rows
            .iter()
            .map(|row| (row.row.key.repository().to_owned(), row.row.key.number().0))
            .collect();
        let expected = [
            ("o/r", 3),
            ("o/a", 9),
            ("o/r", 1),
            ("o/r", 2),
            ("o/b", 1),
            ("o/r2", 1),
        ]
        .map(|(repository, number)| (repository.to_owned(), number));
        assert_eq!(keys, expected);
        for (index, row) in rows.iter().enumerate() {
            for (other, earlier) in rows.iter().enumerate() {
                assert_eq!(
                    pull_after(&PullCursor::of(earlier), row),
                    other < index,
                    "row {index} after cursor {other}"
                );
            }
        }
    }

    #[test]
    fn micros_round_down_to_whole_microseconds() {
        assert_eq!(micros(UNIX_EPOCH + Duration::from_nanos(10_999)), 10);
        assert_eq!(micros(UNIX_EPOCH), 0);
        assert_eq!(micros(UNIX_EPOCH - Duration::from_nanos(1)), -1);
        assert_eq!(micros(UNIX_EPOCH - Duration::from_micros(3)), -3);
        let cursor = ItemCursor::of(&listed(1, Some(UNIX_EPOCH + Duration::from_nanos(5_999))));
        assert_eq!(cursor.updated_at, Some(5));
    }
}
