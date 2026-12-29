//! [`MemoryItemDag`], the work-item DAG in memory, its node rows, edges and pull rows, for tests
//! and for planners that run without Postgres.
//!
//! The committed state sits behind a short [`RwLock`]. A locked transaction holds the writer
//! mutex for its whole life, as the Postgres store holds `JOB_QUEUE_LOCK_KEY`, works on a copy
//! of the committed state and publishes it at [`commit`](LockedItems::commit); dropping it
//! discards the copy. The lock-free reads take only the `RwLock`, never the writer mutex, and
//! each answers from one read of the committed state, so it sees one moment. The store's clock
//! is [`SystemTime::now`], read once when a transaction begins.
//!
//! A store made [`with_watch_log`](MemoryItemDag::with_watch_log) has a
//! [`MemoryWatchLog`] attached. A transaction keeps the events it appends, and its commit,
//! under the committed state's write guard, appends them all and only then publishes the state.
//! The append is all or nothing: a failed commit returns [`TrackedItemsError::OutOfRange`],
//! leaves no event in the log and the state unpublished. A rollback or a drop discards the
//! events, and so does a store with no log attached.
//!
//! The projects the Control API reads are seeded with [`MemoryItemDag::with_project`]; the
//! store holds no other project table.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::SystemTime;

use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::item_dag::pull::{PullKey, PullRowWrite};
use mintswarm_domain::item_dag::{Depth, Edge, EdgeKind, ItemKey, ItemRow, ItemState, RowWrite};
use mintswarm_domain::tracker::RepoRole;
use mintswarm_proto::watch::v1::WatchEvent;
use tokio::sync::{Mutex, OwnedMutexGuard};

use super::sources::SourceItem;
use super::{
    ActiveItem, ItemDag, ItemQuery, ItemSelect, ItemWrite, Listed, ListedItem, ListedPull,
    LockedItems, Mark, NodeRef, ProjectQuery, ProjectView, PullQuery, PullStamp, PullWrite,
    StoredItem, StoredPull, TrackedItems, TrackedItemsError, Written, check, check_against,
    check_pull, check_sources, check_sources_depth, item_after, item_order, open_blockers_of,
    pull_after, pull_order, stub_row, with_edges, written_pull, written_row,
};
use crate::store::RowVersion;
use crate::watch::MemoryWatchLog;

/// A node row with its bookkeeping.
#[derive(Clone, Debug)]
struct Node {
    row: ItemRow,
    version: RowVersion,
    judged_with: Option<String>,
    admitted_permission: Option<RepoRole>,
    inadmissible_since: Option<SystemTime>,
    msw_state_since: Option<SystemTime>,
    waiting_since: Option<SystemTime>,
    reconciled_at: SystemTime,
}

/// The rows, each row's outgoing edges, the pull rows, each row's source items, and the
/// projects.
#[derive(Clone, Debug, Default)]
struct State {
    rows: BTreeMap<ItemKey, Node>,
    edges: BTreeMap<ItemKey, BTreeSet<Edge>>,
    pulls: BTreeMap<PullKey, StoredPull>,
    sources: BTreeMap<ItemKey, BTreeSet<SourceItem>>,
    projects: BTreeMap<ProjectId, ProjectView>,
}

impl State {
    /// The reference of `key`'s row, with its state and depth.
    fn node_ref(&self, key: &ItemKey) -> Option<NodeRef> {
        let row = &self.rows.get(key)?.row;
        Some(NodeRef {
            key: key.clone(),
            state: row.state,
            depth: row.depth,
        })
    }

    /// `stored` with its references and linked pull rows, its children and the rows it blocks
    /// only when `incoming` is set.
    fn listed(&self, mut stored: StoredItem, incoming: bool) -> ListedItem {
        let refs = |keys: &BTreeSet<ItemKey>| {
            if incoming {
                keys.iter().filter_map(|key| self.node_ref(key)).collect()
            } else {
                Vec::new()
            }
        };
        let children = refs(&stored.item.children);
        let blocking = refs(&stored.item.blocking);
        if !incoming {
            stored.item.children.clear();
            stored.item.blocking.clear();
        }
        let key = &stored.item.row.key;
        ListedItem {
            parent: stored
                .item
                .parent
                .as_ref()
                .and_then(|key| self.node_ref(key)),
            children,
            blocking,
            pulls: self
                .pulls
                .values()
                .filter(|pull| pull.row.item.as_ref() == Some(key))
                .cloned()
                .collect(),
            stored,
        }
    }

    fn projects(&self, query: &ProjectQuery) -> Listed<ProjectView> {
        let rows = self
            .projects
            .values()
            .filter(|view| {
                query
                    .after
                    .as_ref()
                    .is_none_or(|after| view.project > *after)
            })
            .take(query.limit.saturating_add(1))
            .cloned()
            .collect();
        Listed::page(None, rows, query.limit)
    }

    fn list(&self, query: &ItemQuery) -> Listed<ListedItem> {
        let Some(project) = self.projects.get(&query.project) else {
            return Listed::unknown();
        };
        let repository = project.tracker_repository();
        let in_tracker =
            |key: &&ItemKey| key.project() == &query.project && key.repository() == repository;
        match &query.select {
            ItemSelect::One(issue) => {
                let key = ItemKey::new(query.project.clone(), repository.as_str(), issue.clone());
                let rows = if repository.is_empty() {
                    Vec::new()
                } else {
                    self.item(&key)
                        .map(|stored| self.listed(stored, query.incoming))
                        .into_iter()
                        .collect()
                };
                Listed::page(Some(project.clone()), rows, 1)
            }
            ItemSelect::Page {
                filter,
                after,
                limit,
            } => {
                let mut rows: Vec<StoredItem> = self
                    .rows
                    .iter()
                    .filter(|(key, node)| in_tracker(key) && node.row.depth == Depth::Full)
                    .filter_map(|(key, _)| self.item(key))
                    .filter(|stored| filter.matches(stored))
                    .filter(|stored| after.as_ref().is_none_or(|after| item_after(after, stored)))
                    .collect();
                rows.sort_by(item_order);
                rows.truncate(limit.saturating_add(1));
                let rows = rows
                    .into_iter()
                    .map(|stored| self.listed(stored, query.incoming))
                    .collect();
                Listed::page(Some(project.clone()), rows, *limit)
            }
        }
    }

    /// `stored` with the reference of its linked row.
    fn listed_pull(&self, stored: StoredPull) -> ListedPull {
        ListedPull {
            item: stored.row.item.as_ref().and_then(|key| self.node_ref(key)),
            stored,
        }
    }

    fn pulls(&self, query: &PullQuery) -> Listed<ListedPull> {
        let Some(project) = self.projects.get(&query.project) else {
            return Listed::unknown();
        };
        let repository = project.tracker_repository();
        let mut rows: Vec<StoredPull> = self
            .pulls
            .values()
            .filter(|pull| pull.row.key.project() == &query.project)
            .filter(|pull| query.filter.matches(pull, &repository))
            .filter(|pull| {
                query
                    .after
                    .as_ref()
                    .is_none_or(|after| pull_after(after, pull))
            })
            .cloned()
            .collect();
        rows.sort_by(pull_order);
        rows.truncate(query.limit.saturating_add(1));
        let rows = rows
            .into_iter()
            .map(|stored| self.listed_pull(stored))
            .collect();
        Listed::page(Some(project.clone()), rows, query.limit)
    }

    fn pull(&self, key: &PullKey) -> Listed<ListedPull> {
        let Some(project) = self.projects.get(key.project()) else {
            return Listed::unknown();
        };
        let rows = self
            .pulls
            .get(key)
            .cloned()
            .map(|stored| self.listed_pull(stored))
            .into_iter()
            .collect();
        Listed::page(Some(project.clone()), rows, 1)
    }

    /// Links the pull rows of `key`'s project whose `head_item` is its issue and that are
    /// linked to nothing to `key`, raising their versions and stamping them, and gives their
    /// keys.
    fn link_pulls(&mut self, key: &ItemKey, now: SystemTime) -> BTreeSet<PullKey> {
        let mut linked = BTreeSet::new();
        for pull in self.pulls.values_mut() {
            let row = &mut pull.row;
            if row.key.project() == key.project()
                && row.head_item.as_ref() == Some(key.issue())
                && row.item.is_none()
            {
                row.item = Some(key.clone());
                pull.version = pull.version.next();
                pull.reconciled_at = now;
                linked.insert(row.key.clone());
            }
        }
        linked
    }

    /// Clears the links of the pull rows linked to `key`, raising their versions and stamping
    /// them, and gives their keys.
    fn unlink_pulls(&mut self, key: &ItemKey, now: SystemTime) -> BTreeSet<PullKey> {
        let mut unlinked = BTreeSet::new();
        for pull in self.pulls.values_mut() {
            if pull.row.item.as_ref() == Some(key) {
                pull.row.item = None;
                pull.version = pull.version.next();
                pull.reconciled_at = now;
                unlinked.insert(pull.row.key.clone());
            }
        }
        unlinked
    }

    fn write_pull(
        &mut self,
        write: PullWrite,
        now: SystemTime,
    ) -> Result<RowVersion, TrackedItemsError> {
        check_pull(&write)?;
        if let Some(item) = written_pull(&write).and_then(|row| row.item.as_ref())
            && self
                .rows
                .get(item)
                .is_none_or(|node| node.row.depth != Depth::Full)
        {
            return Err(TrackedItemsError::Invalid(
                "a pull row links only to a full row".to_owned(),
            ));
        }
        let mark = |mark: Mark, was: Option<SystemTime>| match mark {
            Mark::Keep => was,
            Mark::Clear => None,
            Mark::Now => Some(now),
        };
        match write.row {
            PullRowWrite::Insert(row) => {
                if self.pulls.contains_key(&write.key) {
                    return Err(TrackedItemsError::Conflict);
                }
                self.pulls.insert(
                    write.key,
                    StoredPull {
                        row,
                        version: RowVersion::FIRST,
                        phase_since: now,
                        ready_at: mark(write.ready_at, None),
                        reconciled_at: now,
                    },
                );
                Ok(RowVersion::FIRST)
            }
            PullRowWrite::Update(_) | PullRowWrite::Unchanged => {
                let pull = self
                    .pulls
                    .get_mut(&write.key)
                    .ok_or(TrackedItemsError::NotFound)?;
                if Some(pull.version) != write.expected {
                    return Err(TrackedItemsError::Conflict);
                }
                if let PullRowWrite::Update(row) = write.row {
                    pull.row = row;
                    // `check_pull` refuses a cleared `phase_since`.
                    if write.phase_since == Mark::Now {
                        pull.phase_since = now;
                    }
                    pull.ready_at = mark(write.ready_at, pull.ready_at);
                    pull.version = pull.version.next();
                }
                pull.reconciled_at = now;
                Ok(pull.version)
            }
        }
    }

    /// The active set of `project`, sorted by key: its admitted or admissible rows, and the
    /// stubs an admitted open row names as its `blocked_by` targets.
    fn active_set(&self, project: &ProjectId) -> Vec<ActiveItem> {
        let mut keys: BTreeSet<&ItemKey> = self
            .rows
            .iter()
            .filter(|(key, node)| {
                key.project() == project && (node.row.admitted || node.row.admissible)
            })
            .map(|(key, _)| key)
            .collect();
        for (source, edges) in &self.edges {
            let admitted_open = self
                .rows
                .get(source)
                .is_some_and(|node| node.row.admitted && node.row.state == ItemState::Open);
            if source.project() != project || !admitted_open {
                continue;
            }
            keys.extend(edges.iter().filter_map(|edge| {
                let blocking_stub = edge.kind == EdgeKind::BlockedBy
                    && self
                        .rows
                        .get(&edge.to)
                        .is_some_and(|node| node.row.depth == Depth::Stub);
                blocking_stub.then_some(&edge.to)
            }));
        }
        keys.into_iter()
            .filter_map(|key| {
                let node = self.rows.get(key)?;
                Some(ActiveItem {
                    key: key.clone(),
                    full: node.row.depth == Depth::Full,
                })
            })
            .collect()
    }

    /// Every pull row of `project` with its times and link, sorted by key.
    fn pull_stamps(&self, project: &ProjectId) -> Vec<PullStamp> {
        self.pulls
            .iter()
            .filter(|(key, _)| key.project() == project)
            .map(|(key, pull)| PullStamp {
                key: key.clone(),
                updated_at: pull.row.facts.updated_at,
                closed_at: pull.row.facts.closed_at,
                linked: pull.row.item.is_some(),
            })
            .collect()
    }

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
            admitted_permission: node.admitted_permission,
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

    /// Deletes `key`'s row with every edge from or to it and its source items, as the cascades
    /// do, and clears the links to it, as the foreign key's `ON DELETE SET NULL` does, raising
    /// no version.
    fn delete(&mut self, key: &ItemKey) {
        self.sources.remove(key);
        for pull in self.pulls.values_mut() {
            if pull.row.item.as_ref() == Some(key) {
                pull.row.item = None;
            }
        }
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
                        admitted_permission: write.bookkeeping.admitted_permission,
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
                        node.admitted_permission = write.bookkeeping.admitted_permission;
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
                        node.admitted_permission = write.bookkeeping.admitted_permission;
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
        if written_row(&write).is_some_and(|row| row.depth == Depth::Full) {
            written.linked = self.link_pulls(&key, now);
        }

        let old_targets = if let RowWrite::Demote { state } = write.row {
            written.unlinked = self.unlink_pulls(&key, now);
            let old_targets = self.take_outgoing(&key);
            if self.pointed_at(&key) {
                let node = self.rows.get_mut(&key).ok_or(TrackedItemsError::NotFound)?;
                node.row = stub_row(key.clone(), state);
                node.version = node.version.next();
                node.judged_with = None;
                node.admitted_permission = None;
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
                            admitted_permission: None,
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

/// The work-item DAG in memory. Clones share one store, and the watch log attached to it.
#[derive(Clone, Debug, Default)]
pub struct MemoryItemDag {
    committed: Arc<RwLock<State>>,
    writer: Arc<Mutex<()>>,
    watch_log: Option<Arc<MemoryWatchLog>>,
}

impl MemoryItemDag {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// The store with `project` among the projects its Control API reads serve, replacing an
    /// earlier one of the same id. Its repositories are folded to ASCII lower case and each kept
    /// once, as Postgres holds a repository once per host (`project_repositories_repository`),
    /// so both stores hold the same entries, ordered by name in byte order. Between hosts of one
    /// name Postgres breaks the tie by `repo_key`, which the view does not hold; this store
    /// breaks it by host name.
    #[must_use]
    pub fn with_project(self, mut project: ProjectView) -> Self {
        for (_, repository) in &mut project.repositories {
            repository.make_ascii_lowercase();
        }
        project
            .repositories
            .sort_by(|(a_host, a), (b_host, b)| a.cmp(b).then(a_host.name().cmp(b_host.name())));
        project.repositories.dedup();
        self.committed
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .projects
            .insert(project.project.clone(), project);
        self
    }

    /// The store with `log` attached: a transaction's [`append_events`](TrackedItems::append_events)
    /// reach it when the transaction commits.
    #[must_use]
    pub fn with_watch_log(self, log: Arc<MemoryWatchLog>) -> Self {
        Self {
            watch_log: Some(log),
            ..self
        }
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
/// on a copy of the committed state that [`commit`](LockedItems::commit) publishes. The events
/// it appends wait in it until the commit.
#[derive(Debug)]
pub struct MemoryLockedItems {
    _writer: OwnedMutexGuard<()>,
    committed: Arc<RwLock<State>>,
    state: State,
    now: SystemTime,
    watch_log: Option<Arc<MemoryWatchLog>>,
    pending: Vec<(WatchEvent, SystemTime)>,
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
            watch_log: self.watch_log.clone(),
            pending: Vec::new(),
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

    async fn active_set(&self, project: &ProjectId) -> Result<Vec<ActiveItem>, TrackedItemsError> {
        Ok(self.read(|state| state.active_set(project)))
    }

    async fn pull_stamps(&self, project: &ProjectId) -> Result<Vec<PullStamp>, TrackedItemsError> {
        Ok(self.read(|state| state.pull_stamps(project)))
    }

    async fn projects(
        &self,
        query: &ProjectQuery,
    ) -> Result<Listed<ProjectView>, TrackedItemsError> {
        Ok(self.read(|state| state.projects(query)))
    }

    async fn list(&self, query: &ItemQuery) -> Result<Listed<ListedItem>, TrackedItemsError> {
        Ok(self.read(|state| state.list(query)))
    }

    async fn pulls(&self, query: &PullQuery) -> Result<Listed<ListedPull>, TrackedItemsError> {
        Ok(self.read(|state| state.pulls(query)))
    }

    async fn pull(&self, key: &PullKey) -> Result<Listed<ListedPull>, TrackedItemsError> {
        Ok(self.read(|state| state.pull(key)))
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

    async fn pull(&mut self, key: &PullKey) -> Result<Option<StoredPull>, TrackedItemsError> {
        Ok(self.state.pulls.get(key).cloned())
    }

    async fn write_pull(&mut self, write: PullWrite) -> Result<RowVersion, TrackedItemsError> {
        // A refused write leaves the copy as it was.
        let mut next = self.state.clone();
        let version = next.write_pull(write, self.now)?;
        self.state = next;
        Ok(version)
    }

    async fn delete_pull(&mut self, key: &PullKey) -> Result<bool, TrackedItemsError> {
        Ok(self.state.pulls.remove(key).is_some())
    }

    async fn append_events(
        &mut self,
        events: Vec<WatchEvent>,
        at: SystemTime,
    ) -> Result<(), TrackedItemsError> {
        if self.watch_log.is_some() {
            self.pending
                .extend(events.into_iter().map(|event| (event, at)));
        }
        Ok(())
    }

    async fn add_sources(
        &mut self,
        key: &ItemKey,
        sources: &BTreeSet<SourceItem>,
    ) -> Result<u64, TrackedItemsError> {
        check_sources(key, sources)?;
        let depth = self
            .state
            .rows
            .get(key)
            .ok_or(TrackedItemsError::NotFound)?
            .row
            .depth;
        check_sources_depth(depth)?;
        let held = self.state.sources.entry(key.clone()).or_default();
        let added = sources
            .iter()
            .filter(|source| held.insert((*source).clone()))
            .count();
        if held.is_empty() {
            self.state.sources.remove(key);
        }
        Ok(u64::try_from(added).unwrap_or(u64::MAX))
    }

    async fn sources(&mut self, key: &ItemKey) -> Result<BTreeSet<SourceItem>, TrackedItemsError> {
        Ok(self.state.sources.get(key).cloned().unwrap_or_default())
    }
}

impl LockedItems for MemoryLockedItems {
    async fn commit(self) -> Result<(), TrackedItemsError> {
        // Under the write guard, so a reader that sees an event and then reads the DAG waits
        // until the state is in place; a failed append stores no event and leaves the state
        // unpublished.
        let mut committed = self
            .committed
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(log) = &self.watch_log {
            log.append_all_now(self.pending)
                .map_err(|error| TrackedItemsError::OutOfRange(error.to_string()))?;
        }
        *committed = self.state;
        Ok(())
    }

    async fn rollback(self) -> Result<(), TrackedItemsError> {
        Ok(())
    }
}
