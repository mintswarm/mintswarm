//! [`MemoryItemDag`], the work-item DAG in memory, for tests and for planners that run without
//! Postgres.
//!
//! The committed state sits behind a short [`RwLock`]. A locked transaction holds the writer
//! mutex for its whole life, as the Postgres store holds `JOB_QUEUE_LOCK_KEY`, works on a copy
//! of the committed state and publishes it at [`commit`](LockedItems::commit); dropping it
//! discards the copy. The lock-free reads take only the `RwLock`, never the writer mutex. The
//! store's clock is [`SystemTime::now`], read once when a transaction begins.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::SystemTime;

use mintswarm_domain::item_dag::{Depth, Edge, ItemKey, ItemRow, ItemState, RowWrite};
use tokio::sync::{Mutex, OwnedMutexGuard};

use super::{
    ItemDag, ItemWrite, LockedItems, Mark, StoredItem, TrackedItems, TrackedItemsError, Written,
    check, check_against, open_blockers_of, stub_row, with_edges,
};
use crate::store::RowVersion;

/// A node row with its bookkeeping.
#[derive(Clone, Debug)]
struct Node {
    row: ItemRow,
    version: RowVersion,
    judged_with: Option<String>,
    inadmissible_since: Option<SystemTime>,
    msw_state_since: Option<SystemTime>,
    waiting_since: Option<SystemTime>,
    reconciled_at: SystemTime,
}

/// The rows and each row's outgoing edges.
#[derive(Clone, Debug, Default)]
struct State {
    rows: BTreeMap<ItemKey, Node>,
    edges: BTreeMap<ItemKey, BTreeSet<Edge>>,
}

impl State {
    /// Whether any edge points at `key`.
    fn pointed_at(&self, key: &ItemKey) -> bool {
        self.edges
            .values()
            .any(|edges| edges.iter().any(|edge| &edge.to == key))
    }

    fn item(&self, key: &ItemKey) -> Option<StoredItem> {
        let node = self.rows.get(key)?;
        // Every edge's target has a row: a write creates the stubs, and a deletion takes the
        // edges pointing at the row with it.
        let outgoing = self
            .edges
            .get(key)
            .into_iter()
            .flatten()
            .filter_map(|edge| {
                let target = &self.rows.get(&edge.to)?.row;
                Some((edge.kind, edge.to.clone(), target.state, target.depth))
            });
        let incoming = self.edges.iter().flat_map(|(source, edges)| {
            edges
                .iter()
                .filter(|edge| &edge.to == key)
                .map(|edge| (edge.kind, source.clone()))
        });
        Some(StoredItem {
            item: with_edges(node.row.clone(), outgoing, incoming),
            version: node.version,
            judged_with: node.judged_with.clone(),
            inadmissible_since: node.inadmissible_since,
            msw_state_since: node.msw_state_since,
            waiting_since: node.waiting_since,
            reconciled_at: node.reconciled_at,
        })
    }

    /// Removes `key`'s outgoing edges and gives their targets.
    fn take_outgoing(&mut self, key: &ItemKey) -> BTreeSet<ItemKey> {
        self.edges
            .remove(key)
            .into_iter()
            .flatten()
            .map(|edge| edge.to)
            .collect()
    }

    /// Deletes `key`'s row with every edge from or to it, as the cascade does.
    fn delete(&mut self, key: &ItemKey) {
        self.rows.remove(key);
        self.edges.remove(key);
        for edges in self.edges.values_mut() {
            edges.retain(|edge| &edge.to != key);
        }
        self.edges.retain(|_, edges| !edges.is_empty());
    }

    fn write(&mut self, write: ItemWrite, now: SystemTime) -> Result<Written, TrackedItemsError> {
        check(&write)?;
        let key = write.key.clone();
        let mark = |mark: Mark, was: Option<SystemTime>| match mark {
            Mark::Keep => was,
            Mark::Clear => None,
            Mark::Now => Some(now),
        };
        let mut version = match &write.row {
            RowWrite::Insert(row) => {
                if self.rows.contains_key(&key) {
                    return Err(TrackedItemsError::Conflict);
                }
                self.rows.insert(
                    key.clone(),
                    Node {
                        row: row.clone(),
                        version: RowVersion::FIRST,
                        judged_with: write.bookkeeping.judged_with.clone(),
                        inadmissible_since: mark(write.bookkeeping.inadmissible_since, None),
                        msw_state_since: mark(write.bookkeeping.msw_state_since, None),
                        waiting_since: mark(write.bookkeeping.waiting_since, None),
                        reconciled_at: now,
                    },
                );
                Some(RowVersion::FIRST)
            }
            RowWrite::Update(_) | RowWrite::Unchanged | RowWrite::Demote { .. } => {
                let node = self.rows.get(&key).ok_or(TrackedItemsError::NotFound)?;
                if Some(node.version) != write.expected {
                    return Err(TrackedItemsError::Conflict);
                }
                check_against(&write, node.row.depth)?;
                let node = self.rows.get_mut(&key).ok_or(TrackedItemsError::NotFound)?;
                match &write.row {
                    RowWrite::Update(row) => {
                        node.row = row.clone();
                        node.judged_with = write.bookkeeping.judged_with.clone();
                        node.inadmissible_since = mark(
                            write.bookkeeping.inadmissible_since,
                            node.inadmissible_since,
                        );
                        node.msw_state_since =
                            mark(write.bookkeeping.msw_state_since, node.msw_state_since);
                        node.waiting_since =
                            mark(write.bookkeeping.waiting_since, node.waiting_since);
                        node.version = node.version.next();
                        node.reconciled_at = now;
                    }
                    // A write of the edges raises the version; a write that changes nothing
                    // only stamps the row.
                    RowWrite::Unchanged => {
                        node.judged_with = write.bookkeeping.judged_with.clone();
                        if write.edges.is_some() {
                            node.version = node.version.next();
                        }
                        node.reconciled_at = now;
                    }
                    // A demotion writes the row below, once its edges are gone.
                    RowWrite::Insert(_) | RowWrite::Demote { .. } => {}
                }
                Some(node.version)
            }
        };

        let mut written = Written::default();
        let old_targets = if let RowWrite::Demote { state } = write.row {
            let old_targets = self.take_outgoing(&key);
            if self.pointed_at(&key) {
                let node = self.rows.get_mut(&key).ok_or(TrackedItemsError::NotFound)?;
                node.row = stub_row(key.clone(), state);
                node.version = node.version.next();
                node.judged_with = None;
                node.inadmissible_since = None;
                node.msw_state_since = None;
                node.waiting_since = None;
                node.reconciled_at = now;
                version = Some(node.version);
            } else {
                self.delete(&key);
                written.deleted.insert(key.clone());
                version = None;
            }
            old_targets
        } else if let Some(edges) = write.edges {
            let old_targets = self.take_outgoing(&key);
            for edge in &edges {
                if !self.rows.contains_key(&edge.to) {
                    let state = write
                        .stub_states
                        .get(&edge.to)
                        .copied()
                        .unwrap_or(ItemState::Unknown);
                    self.rows.insert(
                        edge.to.clone(),
                        Node {
                            row: stub_row(edge.to.clone(), state),
                            version: RowVersion::FIRST,
                            judged_with: None,
                            inadmissible_since: None,
                            msw_state_since: None,
                            waiting_since: None,
                            reconciled_at: now,
                        },
                    );
                    written.created.insert(edge.to.clone());
                }
            }
            if !edges.is_empty() {
                self.edges.insert(key.clone(), edges);
            }
            old_targets
        } else {
            BTreeSet::new()
        };

        for candidate in old_targets.into_iter().chain([key.clone()]) {
            let orphan = self
                .rows
                .get(&candidate)
                .is_some_and(|node| node.row.depth == Depth::Stub)
                && !self.pointed_at(&candidate);
            if orphan {
                self.delete(&candidate);
                written.deleted.insert(candidate);
            }
        }
        if written.deleted.contains(&key) {
            version = None;
        }
        written.version = version;
        Ok(written)
    }
}

/// The work-item DAG in memory. Clones share one store.
#[derive(Clone, Debug, Default)]
pub struct MemoryItemDag {
    committed: Arc<RwLock<State>>,
    writer: Arc<Mutex<()>>,
}

impl MemoryItemDag {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    fn read<T>(&self, read: impl FnOnce(&State) -> T) -> T {
        read(
            &self
                .committed
                .read()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }
}

/// A locked transaction of a [`MemoryItemDag`]: it holds the store's writer mutex, and works
/// on a copy of the committed state that [`commit`](LockedItems::commit) publishes.
#[derive(Debug)]
pub struct MemoryLockedItems {
    _writer: OwnedMutexGuard<()>,
    committed: Arc<RwLock<State>>,
    state: State,
    now: SystemTime,
}

impl ItemDag for MemoryItemDag {
    type Locked = MemoryLockedItems;

    async fn begin(&self) -> Result<MemoryLockedItems, TrackedItemsError> {
        let writer = Arc::clone(&self.writer).lock_owned().await;
        let state = self.read(State::clone);
        Ok(MemoryLockedItems {
            _writer: writer,
            committed: Arc::clone(&self.committed),
            state,
            now: SystemTime::now(),
        })
    }

    async fn item(&self, key: &ItemKey) -> Result<Option<StoredItem>, TrackedItemsError> {
        Ok(self.read(|state| state.item(key)))
    }

    async fn open_blockers(&self, key: &ItemKey) -> Result<Option<u64>, TrackedItemsError> {
        Ok(self
            .read(|state| state.item(key))
            .map(|stored| open_blockers_of(&stored.item)))
    }
}

impl TrackedItems for MemoryLockedItems {
    async fn item(&mut self, key: &ItemKey) -> Result<Option<StoredItem>, TrackedItemsError> {
        Ok(self.state.item(key))
    }

    async fn open_blockers(&mut self, key: &ItemKey) -> Result<Option<u64>, TrackedItemsError> {
        Ok(self
            .state
            .item(key)
            .map(|stored| open_blockers_of(&stored.item)))
    }

    async fn write(&mut self, write: ItemWrite) -> Result<Written, TrackedItemsError> {
        // A refused write leaves the copy as it was.
        let mut next = self.state.clone();
        let written = next.write(write, self.now)?;
        self.state = next;
        Ok(written)
    }
}

impl LockedItems for MemoryLockedItems {
    async fn commit(self) -> Result<(), TrackedItemsError> {
        *self
            .committed
            .write()
            .unwrap_or_else(PoisonError::into_inner) = self.state;
        Ok(())
    }

    async fn rollback(self) -> Result<(), TrackedItemsError> {
        Ok(())
    }
}
