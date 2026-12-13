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
//!   the rows a sweep reconciles whatever the tracker lists, and [`ItemDag::pull_stamps`], the
//!   times and link of every pull row. They take no lock and read the last committed state, in
//!   Postgres in one read-only snapshot. Such a read can be stale once it returns: a caller that
//!   writes on its strength reads again under the lock.
//! - **Writes.** [`TrackedItems::write`] applies one [`ItemWrite`]: the row write by
//!   `row_version`, the replacement of the row's outgoing edges, the stubs for absent targets,
//!   the demotion of a full row, and the deletion of every stub no edge points at any more, in
//!   that order and in the same transaction.
//!
//! - **Pull rows.** [`TrackedItems::write_pull`] applies one [`PullWrite`] to
//!   `mintswarm.item_dag_pulls` by `row_version`, and [`TrackedItems::delete_pull`] deletes a
//!   row. A pull row's link names a full node row of its `head_item`: an `Insert` or `Update`
//!   of a full node row links the project's unlinked pull rows whose `head_item` is its issue,
//!   and a demotion clears the links to the row before it becomes a stub or is deleted, each
//!   raising the pull row's version and stamping it. Only the project's tracker repository holds
//!   full rows, so matching `head_item` on the written key's repository is exact.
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
mod sql;
pub mod sweep;
pub mod trigger;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::time::SystemTime;

use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::item_dag::pull::{PullKey, PullRow, PullRowWrite};
use mintswarm_domain::item_dag::{
    Depth, Edge, EdgeKind, ItemKey, ItemRow, ItemState, RowWrite, TrackedItem,
};

use crate::queue::{TxError, TxFailure};
use crate::store::RowVersion;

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
    /// The work-branch commit `tracker.ingest` and `tracker.kinds` were read at; `None` on a
    /// stub.
    pub judged_with: Option<String>,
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
/// and applies the three marks, an `Unchanged` write writes `judged_with` and keeps every mark
/// whatever it says, and a demotion to a stub clears all of them, as a stub the store creates
/// holds none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bookkeeping {
    /// The work-branch commit the row was judged with, written as given.
    pub judged_with: Option<String>,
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
        matches!(self, Self::Lock(_) | Self::Postgres(_) | Self::Pool(_))
    }
}

impl From<TxError> for TrackedItemsError {
    fn from(error: TxError) -> Self {
        match error {
            TxError::Pool(error) => Self::Pool(error),
            TxError::Postgres(error) => Self::Postgres(error),
            TxError::Lock(error) => Self::Lock(error),
        }
    }
}

impl TxFailure for TrackedItemsError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Postgres(error) | Self::Lock(error) => error.code().is_some(),
            Self::Pool(_) => false,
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
    use mintswarm_domain::ids::{IssueNumber, ProjectId};
    use mintswarm_domain::item_dag::Edge;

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
}
