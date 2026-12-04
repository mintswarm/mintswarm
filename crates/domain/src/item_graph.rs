//! The item graph: an in-memory graph of tracker issues, their states and the parent and
//! blocked-by edges between them.
//!
//! Each node is keyed by any ordered key `K`, such as an [`ItemRef`]. A node owns its outgoing
//! edges (D6): a `parent` edge goes from the child to its parent, and a `blocked_by` edge from
//! the blocked issue to its blocker. [`ItemGraph::observe`] replaces a node's outgoing edges
//! whole and keeps each target it does not hold yet as a stub: a node with a state but no
//! edges of its own. A stub stays while an edge points at it.
//!
//! A blocker whose state is [`ItemState::Unknown`] counts as open, so an issue nobody could
//! read keeps blocking. Every query is one hop: nothing walks the graph, so cycles, which the
//! tracker allows, are harmless.
//!
//! The edge rules, [`outgoing`], [`targets`] and [`EdgeDelta`], are pure functions over edge
//! sets, so a caller that keeps its own edges uses the same rules as the graph.

#![warn(missing_docs)]

use std::collections::{BTreeMap, BTreeSet};

use crate::ids::IssueNumber;
use crate::names::named_enum;

/// An issue on the tracker: a repository in `owner/name` form and an issue number.
///
/// [`ItemRef::new`] folds the repository to ASCII lower case, so two spellings of one
/// repository give one reference. References order by repository, then by issue number.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ItemRef {
    repository: String,
    issue: IssueNumber,
}

impl ItemRef {
    /// The reference to `issue` in `repository` (`owner/name`, any case).
    pub fn new(repository: impl Into<String>, issue: IssueNumber) -> Self {
        let mut repository = repository.into();
        repository.make_ascii_lowercase();
        Self { repository, issue }
    }

    /// The repository, `owner/name` in ASCII lower case.
    pub fn repository(&self) -> &str {
        &self.repository
    }

    /// The issue number.
    pub fn issue(&self) -> &IssueNumber {
        &self.issue
    }
}

named_enum! {
    /// An issue's state as last read from the tracker (§4.2).
    pub enum ItemState {
        /// Open on the tracker.
        Open => "open",
        /// Closed on the tracker.
        Closed => "closed",
        /// Deleted, transferred or no longer readable.
        Gone => "gone",
        /// Not read yet, or the read failed.
        Unknown => "unknown",
    }
}

impl ItemState {
    /// Whether the state counts as open: `Open` and `Unknown` do, `Closed` and `Gone` do not.
    ///
    /// An unknown state counts as open so that a blocker nobody could read keeps blocking.
    pub const fn counts_open(self) -> bool {
        matches!(self, Self::Open | Self::Unknown)
    }

    /// The state of a read that says whether the issue is open, such as
    /// [`Dependency::open`](crate::tracker::Dependency::open).
    pub const fn from_open(open: bool) -> Self {
        if open { Self::Open } else { Self::Closed }
    }
}

named_enum! {
    /// The kind of an outgoing edge (D6).
    pub enum EdgeKind {
        /// From a child to its parent.
        Parent => "parent",
        /// From a blocked issue to the issue that blocks it.
        BlockedBy => "blocked_by",
    }
}

/// An outgoing edge of a node. Its source is always the node that owns it (D6).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Edge<K> {
    /// The kind of the edge.
    pub kind: EdgeKind,
    /// The node the edge points at.
    pub to: K,
}

/// The outgoing edges to `parent` and to `blockers`.
pub fn outgoing<K: Ord + Clone>(
    parent: Option<&K>,
    blockers: impl IntoIterator<Item = K>,
) -> BTreeSet<Edge<K>> {
    parent
        .map(|to| Edge {
            kind: EdgeKind::Parent,
            to: to.clone(),
        })
        .into_iter()
        .chain(blockers.into_iter().map(|to| Edge {
            kind: EdgeKind::BlockedBy,
            to,
        }))
        .collect()
}

/// The targets of the edges of `kind` in `edges`.
pub fn targets<K: Ord + Clone>(edges: &BTreeSet<Edge<K>>, kind: EdgeKind) -> BTreeSet<K> {
    edges
        .iter()
        .filter(|edge| edge.kind == kind)
        .map(|edge| edge.to.clone())
        .collect()
}

/// How a node's outgoing edges changed when they were replaced whole (D6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EdgeDelta<K> {
    /// The blockers the new edges have and the old ones did not.
    pub added: BTreeSet<K>,
    /// The blockers the old edges had and the new ones do not.
    pub removed: BTreeSet<K>,
    /// The parent of the old edges.
    pub parent_before: Option<K>,
    /// The parent of the new edges.
    pub parent_after: Option<K>,
}

impl<K: Ord + Clone> EdgeDelta<K> {
    /// The change from the edges `old` to the edges `new`.
    ///
    /// A parent is the target of the first `parent` edge of a set; [`outgoing`] makes at most
    /// one.
    pub fn between(old: &BTreeSet<Edge<K>>, new: &BTreeSet<Edge<K>>) -> Self {
        let old_blockers = targets(old, EdgeKind::BlockedBy);
        let new_blockers = targets(new, EdgeKind::BlockedBy);
        Self {
            added: new_blockers.difference(&old_blockers).cloned().collect(),
            removed: old_blockers.difference(&new_blockers).cloned().collect(),
            parent_before: targets(old, EdgeKind::Parent).into_iter().next(),
            parent_after: targets(new, EdgeKind::Parent).into_iter().next(),
        }
    }

    /// Whether a blocker was added or removed.
    pub fn blockers_changed(&self) -> bool {
        !self.added.is_empty() || !self.removed.is_empty()
    }

    /// Whether the parent changed, to, from or between nodes.
    pub fn parent_changed(&self) -> bool {
        self.parent_before != self.parent_after
    }
}

/// One node of an [`ItemGraph`]: its state, its outgoing edges and the index of its incoming
/// edges.
#[derive(Clone, Debug)]
struct Node<K> {
    state: ItemState,
    /// Whether the node was observed, or added by `set_state` while unheld; a node that is not
    /// is a stub.
    observed: bool,
    parent: Option<K>,
    blockers: BTreeSet<K>,
    /// The nodes whose `parent` edge points at this one.
    children: BTreeSet<K>,
    /// The nodes whose `blocked_by` edges point at this one.
    blocking: BTreeSet<K>,
}

impl<K> Node<K> {
    fn new(state: ItemState, observed: bool) -> Self {
        Self {
            state,
            observed,
            parent: None,
            blockers: BTreeSet::new(),
            children: BTreeSet::new(),
            blocking: BTreeSet::new(),
        }
    }

    fn pointed_at(&self) -> bool {
        !self.children.is_empty() || !self.blocking.is_empty()
    }
}

/// An in-memory graph of issues keyed by `K`, with each node's state, its outgoing `parent`
/// and `blocked_by` edges, and an index of its incoming edges.
///
/// A node is either observed, through [`observe`](Self::observe), or a stub: the target of an
/// edge that was never observed itself. [`set_state`](Self::set_state) adds a node the graph
/// does not hold as observed, but only changes the state of a node it holds: a stub given a
/// state stays a stub. A stub starts [`ItemState::Unknown`] and is dropped, with its state,
/// once no edge points at it.
#[derive(Clone, Debug)]
pub struct ItemGraph<K> {
    nodes: BTreeMap<K, Node<K>>,
}

impl<K> Default for ItemGraph<K> {
    fn default() -> Self {
        Self {
            nodes: BTreeMap::new(),
        }
    }
}

impl<K: Ord + Clone> ItemGraph<K> {
    /// An empty graph.
    pub fn new() -> Self {
        Self::default()
    }

    /// How many nodes the graph holds, stubs included.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether the graph holds no node.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Whether the graph holds `node`, as an observed node or as a stub.
    pub fn contains(&self, node: &K) -> bool {
        self.nodes.contains_key(node)
    }

    /// Whether `node` is held as a stub; `false` when the graph does not hold it.
    pub fn is_stub(&self, node: &K) -> bool {
        self.nodes.get(node).is_some_and(|node| !node.observed)
    }

    /// The state of `node`, or `None` when the graph does not hold it.
    pub fn state(&self, node: &K) -> Option<ItemState> {
        self.nodes.get(node).map(|node| node.state)
    }

    /// The outgoing edges of `node`; empty for a stub or a node the graph does not hold.
    pub fn edges(&self, node: &K) -> BTreeSet<Edge<K>> {
        self.nodes
            .get(node)
            .map(|node| outgoing(node.parent.as_ref(), node.blockers.iter().cloned()))
            .unwrap_or_default()
    }

    /// Records a read of `node`: its parent and its blockers replace its outgoing edges whole
    /// (D6), and the node counts as observed. Gives how the edges changed.
    ///
    /// A node the graph did not hold starts [`ItemState::Unknown`], and so does a stub made for
    /// each target the graph does not hold. A stub that loses its last incoming edge here is
    /// dropped.
    pub fn observe(
        &mut self,
        node: K,
        parent: Option<K>,
        blockers: impl IntoIterator<Item = K>,
    ) -> EdgeDelta<K> {
        let new_edges = outgoing(parent.as_ref(), blockers);
        let old_edges = self.edges(&node);
        let delta = EdgeDelta::between(&old_edges, &new_edges);

        self.nodes
            .entry(node.clone())
            .or_insert_with(|| Node::new(ItemState::Unknown, true))
            .observed = true;
        self.unlink(&node, &old_edges);
        self.link(&node, &new_edges);

        let new_targets: BTreeSet<&K> = new_edges.iter().map(|edge| &edge.to).collect();
        for edge in &old_edges {
            if !new_targets.contains(&edge.to) {
                self.collect(&edge.to);
            }
        }
        delta
    }

    /// Sets the state of `node` and gives the nodes whose set of open blockers changed: the
    /// nodes `node` blocks, when its state moves between counting as open and not.
    ///
    /// A node the graph does not hold is added as an observed node with no edges; nothing
    /// points at it yet, so the set is empty. A stub stays a stub: it keeps the new state only
    /// while an edge points at it.
    pub fn set_state(&mut self, node: K, state: ItemState) -> BTreeSet<K> {
        let Some(held) = self.nodes.get_mut(&node) else {
            self.nodes.insert(node, Node::new(state, true));
            return BTreeSet::new();
        };
        let before = held.state;
        held.state = state;
        if before.counts_open() == state.counts_open() {
            BTreeSet::new()
        } else {
            held.blocking.clone()
        }
    }

    /// The blockers of `node` whose state counts as open, [`ItemState::Unknown`] included.
    pub fn open_blockers(&self, node: &K) -> BTreeSet<K> {
        let Some(held) = self.nodes.get(node) else {
            return BTreeSet::new();
        };
        held.blockers
            .iter()
            .filter(|blocker| {
                self.state(blocker)
                    .unwrap_or(ItemState::Unknown)
                    .counts_open()
            })
            .cloned()
            .collect()
    }

    /// The parent of `node`, if it has one.
    pub fn parent(&self, node: &K) -> Option<&K> {
        self.nodes.get(node).and_then(|node| node.parent.as_ref())
    }

    /// The nodes whose `parent` edge points at `node`.
    pub fn children(&self, node: &K) -> BTreeSet<K> {
        self.nodes
            .get(node)
            .map(|node| node.children.clone())
            .unwrap_or_default()
    }

    /// The nodes whose `blocked_by` edges point at `node`.
    pub fn blocking(&self, node: &K) -> BTreeSet<K> {
        self.nodes
            .get(node)
            .map(|node| node.blocking.clone())
            .unwrap_or_default()
    }

    /// Stops tracking `node`: drops its outgoing edges, keeps it as a stub with its state while
    /// an edge still points at it, and drops it otherwise. Any of its former targets left as a
    /// stub that nothing points at is dropped too.
    pub fn forget(&mut self, node: &K) {
        let old_edges = self.edges(node);
        let Some(held) = self.nodes.get_mut(node) else {
            return;
        };
        held.observed = false;
        self.unlink(node, &old_edges);
        self.collect(node);
        for edge in &old_edges {
            self.collect(&edge.to);
        }
    }

    /// Removes `edges`, the outgoing edges of `node`, from the node and from the incoming
    /// index of each target.
    fn unlink(&mut self, node: &K, edges: &BTreeSet<Edge<K>>) {
        for edge in edges {
            if let Some(target) = self.nodes.get_mut(&edge.to) {
                match edge.kind {
                    EdgeKind::Parent => target.children.remove(node),
                    EdgeKind::BlockedBy => target.blocking.remove(node),
                };
            }
        }
        if let Some(held) = self.nodes.get_mut(node) {
            held.parent = None;
            held.blockers.clear();
        }
    }

    /// Adds `edges` as the outgoing edges of `node`, making a stub for each target the graph
    /// does not hold and indexing each edge at its target.
    fn link(&mut self, node: &K, edges: &BTreeSet<Edge<K>>) {
        for edge in edges {
            let target = self
                .nodes
                .entry(edge.to.clone())
                .or_insert_with(|| Node::new(ItemState::Unknown, false));
            match edge.kind {
                EdgeKind::Parent => target.children.insert(node.clone()),
                EdgeKind::BlockedBy => target.blocking.insert(node.clone()),
            };
        }
        if let Some(held) = self.nodes.get_mut(node) {
            held.parent = targets(edges, EdgeKind::Parent).into_iter().next();
            held.blockers = targets(edges, EdgeKind::BlockedBy);
        }
    }

    /// Drops `node` when it is a stub that no edge points at.
    fn collect(&mut self, node: &K) {
        if self
            .nodes
            .get(node)
            .is_some_and(|held| !held.observed && !held.pointed_at())
        {
            self.nodes.remove(node);
        }
    }
}
