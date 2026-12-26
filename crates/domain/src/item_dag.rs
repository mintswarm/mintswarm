//! The work-item DAG, design §4.2: the tracked issues of a project, the edges between them and
//! their admission to work.
//!
//! A tracked item is a node row, keyed by [`ItemKey`]. A full row holds what the plane read of
//! an issue it tracks; a stub row holds only the state of an issue a full row points at. Each
//! row owns its outgoing edges (D6): a `parent` edge goes from the child to its parent, and a
//! `blocked_by` edge from the blocked issue to its blocker.
//!
//! [`diff`] compares a row with a fresh read of its issue, an [`Observed`], and gives the
//! [`NodeChange`]: the row write, the replacement of the row's outgoing edges, and the
//! [`ReplanCause`]s for the row itself. [`admissible`] is the admission predicate: the trust
//! answer the caller got from `Trust::eligible`, and a work kind.
//!
//! [`node_type`] gives a full row's raw issue type and its [`NodeKind`] from a read of its issue
//! under `tracker.kinds`, both for the same row write. [`is_work`] tells the rows that are work
//! from the goal and idea rows, which are never work.
//!
//! [`pull`] holds the pull rows' rules: the item a head branch names, the phase of a pull
//! request and the stamps of its row. [`review_request`] holds the review request rule: which
//! review request jobs a pull request opens and how its open ones end.
//!
//! Everything here is pure: the caller reads the tracker and the store, resolves the owner and
//! the trust answer, and writes what [`diff`] gives.

pub mod pull;
pub mod review_request;

use std::collections::BTreeSet;
use std::time::SystemTime;

use crate::ids::{IssueNumber, ProjectId};
use crate::item_graph::{self, EdgeDelta, ItemRef};
use crate::names::named_enum;
use crate::tracker::{Assignee, Dependency, Issue, IssueType, KindSource, Kinds, Login};

pub use crate::item_graph::{EdgeKind, ItemState};

/// The key of a node row: a project and an [`ItemRef`], a repository in `owner/name` form and
/// an issue number.
///
/// [`ItemKey::new`] folds the repository to ASCII lower case, so two spellings of one
/// repository give one key.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ItemKey {
    project: ProjectId,
    item: ItemRef,
}

impl ItemKey {
    /// The key of `issue` in `repository` (`owner/name`, any case) for `project`.
    pub fn new(project: ProjectId, repository: impl Into<String>, issue: IssueNumber) -> Self {
        Self {
            project,
            item: ItemRef::new(repository, issue),
        }
    }

    /// The project the row belongs to.
    pub fn project(&self) -> &ProjectId {
        &self.project
    }

    /// The repository, `owner/name` in ASCII lower case.
    pub fn repository(&self) -> &str {
        self.item.repository()
    }

    /// The issue number.
    pub fn issue(&self) -> &IssueNumber {
        self.item.issue()
    }
}

named_enum! {
    /// How much of an issue a node row holds (§4.2).
    pub enum Depth {
        /// The whole read of an issue the plane tracks: trusted, or admitted.
        Full => "full",
        /// Only the state of an issue a full row points at.
        Stub => "stub",
    }
}

named_enum! {
    /// The kind of a full node row, derived from its issue type: one of the three work kinds,
    /// or a goal or an idea, of the types or labels the optional `goal` and `idea` entries of
    /// `tracker.kinds` name. A goal or an idea row is never work ([`is_work`]).
    pub enum NodeKind {
        /// A Design issue.
        Design => "design",
        /// A Plan issue.
        Plan => "plan",
        /// An implementation issue (a Task).
        Implementation => "implementation",
        /// A milestone-tracking issue: it tracks progress towards a target, and is never work.
        Goal => "goal",
        /// An ungroomed capability request, never work.
        Idea => "idea",
    }
}

impl From<IssueType> for NodeKind {
    fn from(kind: IssueType) -> Self {
        match kind {
            IssueType::Design => Self::Design,
            IssueType::Plan => Self::Plan,
            IssueType::Implementation => Self::Implementation,
        }
    }
}

impl NodeKind {
    /// The work kind this node kind is, `None` for a goal or an idea.
    pub const fn work(self) -> Option<IssueType> {
        match self {
            Self::Design => Some(IssueType::Design),
            Self::Plan => Some(IssueType::Plan),
            Self::Implementation => Some(IssueType::Implementation),
            Self::Goal | Self::Idea => None,
        }
    }
}

named_enum! {
    /// Where an issue was filed (§4.2).
    pub enum Surface {
        /// On the tracker, by a person or another App.
        Tracker => "tracker",
        /// By the plane itself, such as a child a decomposition filed.
        Plane => "plane",
    }
}

/// An outgoing edge of a node row, keyed by [`ItemKey`]. Its source is always the row that
/// owns it (D6).
pub type Edge = item_graph::Edge<ItemKey>;

/// Who filed an issue, where, and who owns it for trust (D5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemProvenance {
    /// The issue's author.
    pub author: Login,
    /// Whether the author is a bot.
    pub author_is_bot: bool,
    /// Where the issue was filed.
    pub surface: Surface,
    /// The owner the D5 rule gives: the person author, the parent's owner for an issue the
    /// plane filed, and `None` for any other bot.
    pub owner: Option<Login>,
}

/// The values a full row keeps as the tracker shows them. They are untrusted text, read as data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackerFields {
    /// The issue's title.
    pub title: String,
    /// The `tracker.short_title` role's value as read; `None` when unset or unread.
    pub short_title: Option<String>,
    /// The `tracker.state` role's value (`msw-state`) as read; `None` when unset or unread.
    pub msw_state: Option<String>,
    /// The issue's assignees, sorted by login and each once.
    pub assignees: Vec<Assignee>,
    /// When the tracker last updated the issue.
    pub updated_at: Option<SystemTime>,
    /// When the issue was closed; `None` while it is open or was reopened.
    pub closed_at: Option<SystemTime>,
}

impl TrackerFields {
    /// Whether a person (an assignee that is no bot) is assigned.
    pub fn person_assigned(&self) -> bool {
        self.assignees.iter().any(|assignee| !assignee.bot)
    }
}

/// The fields of a node row that [`diff`] decides.
///
/// The store's bookkeeping (when the row was judged, since when it is inadmissible, its
/// version, when it was reconciled, since when its `msw-state` holds and since when a person
/// is assigned) is not here: the store and `reconcile` keep it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemRow {
    pub key: ItemKey,
    pub depth: Depth,
    pub state: ItemState,
    /// The issue's raw type, as [`node_type`] gives it: the tracker's type name as spelt in
    /// issue-types mode, the lower-case `tracker.kinds` key of the mapped label in labels mode;
    /// `None` when the issue has none, and always on a stub.
    pub issue_type: Option<String>,
    /// The node kind [`node_type`] derives from the issue type; `None` when the type maps to
    /// none, and always on a stub.
    pub kind: Option<NodeKind>,
    /// The issue's labels, sorted and without duplicates.
    pub labels: Vec<String>,
    /// Who filed the issue; `None` on a stub.
    pub provenance: Option<ItemProvenance>,
    /// How many of the issue's blockers the read could not list.
    pub unread_blockers: u64,
    /// Whether the issue may be admitted: [`admissible`] over the last read.
    pub admissible: bool,
    /// Whether the issue was admitted to work. [`diff`] never changes it (D2).
    pub admitted: bool,
    /// The tracker's values of a full row; `None` on a stub.
    pub tracker: Option<TrackerFields>,
}

/// An issue a row is blocked by, as the store holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blocker {
    pub key: ItemKey,
    pub state: ItemState,
    pub depth: Depth,
}

/// A node row with its edges, as the store reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackedItem {
    pub row: ItemRow,
    /// The target of the row's outgoing `parent` edge.
    pub parent: Option<ItemKey>,
    /// The targets of the row's outgoing `blocked_by` edges.
    pub blockers: Vec<Blocker>,
    /// The rows whose `parent` edge points at this one (incoming).
    pub children: BTreeSet<ItemKey>,
    /// The rows whose `blocked_by` edges point at this one (incoming).
    pub blocking: BTreeSet<ItemKey>,
}

impl TrackedItem {
    /// The row's outgoing edges: `parent` to its parent and `blocked_by` to each blocker. A
    /// stub has none.
    pub fn outgoing(&self) -> BTreeSet<Edge> {
        if self.row.depth == Depth::Stub {
            return BTreeSet::new();
        }
        item_graph::outgoing(
            self.parent.as_ref(),
            self.blockers.iter().map(|blocker| blocker.key.clone()),
        )
    }
}

/// A full read of an issue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedIssue {
    pub key: ItemKey,
    pub state: ItemState,
    /// The issue's raw type, as [`node_type`] gives it, or `None`.
    pub issue_type: Option<String>,
    /// The node kind, as [`node_type`] gives it, or `None`.
    pub kind: Option<NodeKind>,
    /// The labels in any order, duplicates allowed.
    pub labels: Vec<String>,
    /// Who filed it, with the owner the caller resolved under D5.
    pub provenance: ItemProvenance,
    /// The caller's `Trust::eligible` answer over the labels and who set them.
    pub trusted: bool,
    /// The issues that block it, as the read lists them.
    pub blockers: Vec<Dependency>,
    /// How many blockers the read could not list.
    pub unread_blockers: u64,
    /// Its parent, if any.
    pub parent: Option<ItemKey>,
    /// The tracker's values, in any assignee order, duplicates allowed.
    pub tracker: TrackerFields,
}

/// A fresh read of an issue.
#[derive(Clone, Debug, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "a full read is the usual observation, built once per reconcile and read in place"
)]
pub enum Observed {
    /// A full read.
    Issue(ObservedIssue),
    /// A read of the state alone, as for a stub.
    Stub { key: ItemKey, state: ItemState },
}

impl Observed {
    /// The key of the issue read.
    pub fn key(&self) -> &ItemKey {
        match self {
            Self::Issue(issue) => &issue.key,
            Self::Stub { key, .. } => key,
        }
    }
}

/// Why a number needs a `replan` (§7.2).
///
/// [`diff`] gives the causes for the row it compares. `ChildrenChanged` for the old and new
/// parent, and `BlockerStateChanged` for the admitted rows that point at a changed row, need
/// the incoming edges, so `reconcile` raises them from the store.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ReplanCause {
    /// The row became admissible.
    Admissible,
    /// The row stopped being admissible.
    Inadmissible,
    /// The full row's issue closed or went.
    Closed,
    /// The full row's issue reopened.
    Reopened,
    /// The row's blockers changed: its `blocked_by` targets, or how many blockers the read
    /// could not list. `added` and `removed` name the targets, and are both empty when only
    /// the unlisted count changed.
    BlockersChanged {
        added: BTreeSet<ItemKey>,
        removed: BTreeSet<ItemKey>,
    },
    /// A stub's open state changed, or a blocker of the row did.
    BlockerStateChanged,
    /// The row's parent changed.
    ParentChanged,
    /// The row's children changed.
    ChildrenChanged,
    /// The full row's kind changed.
    KindChanged,
}

/// The payload key of a `reconcile` or `replan` job that names the repository of its number:
/// the job's `mintswarm_proto::job::queue::ServiceScope` holds only the project and the
/// number.
const REPOSITORY: &str = "repository";

/// `<kind>:<project>:<repository>#<issue>`, the coalesce key of a per-number job.
fn number_key(kind: &str, key: &ItemKey) -> String {
    format!(
        "{kind}:{}:{}#{}",
        key.project().0,
        key.repository(),
        key.issue().0
    )
}

/// The coalesce key of the `reconcile` job of `key`:
/// `reconcile:<project>:<repository>#<issue>`.
pub fn reconcile_key(key: &ItemKey) -> String {
    number_key("reconcile", key)
}

/// The coalesce key of the `replan` job of `key`: `replan:<project>:<repository>#<issue>`.
pub fn replan_key(key: &ItemKey) -> String {
    number_key("replan", key)
}

/// The payload of the `reconcile` job of `key`: its repository, beside the project and number
/// its scope holds.
pub fn reconcile_payload(key: &ItemKey) -> serde_json::Map<String, serde_json::Value> {
    let mut payload = serde_json::Map::new();
    payload.insert(REPOSITORY.to_owned(), key.repository().into());
    payload
}

/// The key a `reconcile` or `replan` job of `project` and `issue` serves, with the repository
/// its `payload` names, or `None` when the payload names none.
pub fn reconcile_target(
    project: &ProjectId,
    issue: &IssueNumber,
    payload: &serde_json::Value,
) -> Option<ItemKey> {
    let repository = payload.get(REPOSITORY)?.as_str()?;
    Some(ItemKey::new(project.clone(), repository, issue.clone()))
}

impl ReplanCause {
    /// The cause's payload key; a `BlockersChanged` names its targets in keys of their own.
    const fn name(&self) -> &'static str {
        match self {
            Self::Admissible => "admissible",
            Self::Inadmissible => "inadmissible",
            Self::Closed => "closed",
            Self::Reopened => "reopened",
            Self::BlockersChanged { .. } => "blockers_changed",
            Self::BlockerStateChanged => "blocker_state_changed",
            Self::ParentChanged => "parent_changed",
            Self::ChildrenChanged => "children_changed",
            Self::KindChanged => "kind_changed",
        }
    }

    /// The payload of the `replan` job of `key` for `causes`: the repository, and one `true`
    /// key per cause, with `blocker_added:<repository>#<issue>` and
    /// `blocker_removed:<repository>#<issue>` for each target a `BlockersChanged` names.
    ///
    /// Each cause is a top-level key, so the queue's shallow coalesce merge of two such
    /// payloads is the union of their causes.
    pub fn payload(
        key: &ItemKey,
        causes: &BTreeSet<ReplanCause>,
    ) -> serde_json::Map<String, serde_json::Value> {
        let mut payload = reconcile_payload(key);
        for cause in causes {
            payload.insert(cause.name().to_owned(), true.into());
            if let Self::BlockersChanged { added, removed } = cause {
                for (prefix, targets) in [(BLOCKER_ADDED, added), (BLOCKER_REMOVED, removed)] {
                    for target in targets {
                        let name = format!("{prefix}{}#{}", target.repository(), target.issue().0);
                        payload.insert(name, true.into());
                    }
                }
            }
        }
        payload
    }

    /// The causes a `replan` payload of `project` holds, as [`ReplanCause::payload`] writes
    /// them, with every named blocker in one `BlockersChanged`; `None` when a key is neither
    /// the repository nor a cause, or a cause's value is not `true`.
    pub fn from_payload(
        payload: &serde_json::Map<String, serde_json::Value>,
        project: &ProjectId,
    ) -> Option<BTreeSet<ReplanCause>> {
        const SIMPLE: [ReplanCause; 8] = [
            ReplanCause::Admissible,
            ReplanCause::Inadmissible,
            ReplanCause::Closed,
            ReplanCause::Reopened,
            ReplanCause::BlockerStateChanged,
            ReplanCause::ParentChanged,
            ReplanCause::ChildrenChanged,
            ReplanCause::KindChanged,
        ];
        let target = |name: &str| {
            let (repository, issue) = name.rsplit_once('#')?;
            let issue = issue.parse().ok().map(IssueNumber)?;
            Some(ItemKey::new(project.clone(), repository, issue))
        };
        let mut causes = BTreeSet::new();
        let (mut blockers, mut added, mut removed) = (false, BTreeSet::new(), BTreeSet::new());
        for (name, value) in payload {
            if name == REPOSITORY {
                continue;
            }
            if value != &serde_json::Value::Bool(true) {
                return None;
            }
            if let Some(cause) = SIMPLE.iter().find(|cause| cause.name() == name) {
                causes.insert(cause.clone());
            } else if name == "blockers_changed" {
                blockers = true;
            } else if let Some(rest) = name.strip_prefix(BLOCKER_ADDED) {
                added.insert(target(rest)?);
            } else {
                let rest = name.strip_prefix(BLOCKER_REMOVED)?;
                removed.insert(target(rest)?);
            }
        }
        if blockers || !added.is_empty() || !removed.is_empty() {
            causes.insert(ReplanCause::BlockersChanged { added, removed });
        }
        Some(causes)
    }
}

/// The payload key prefix of a blocker a `BlockersChanged` adds.
const BLOCKER_ADDED: &str = "blocker_added:";

/// The payload key prefix of a blocker a `BlockersChanged` removes.
const BLOCKER_REMOVED: &str = "blocker_removed:";

/// Whether an issue may be admitted: trusted, by the one trust predicate's answer, and of a
/// work kind mapped under `tracker.kinds` (#831, decision 1 (c)). A goal or an idea is never
/// admissible.
pub const fn admissible(trust_answer: bool, kind: Option<NodeKind>) -> bool {
    match kind {
        Some(kind) => trust_answer && kind.work().is_some(),
        None => false,
    }
}

/// Whether a row is work: a full row whose kind is neither a goal nor an idea, typed or not.
/// A stub is not.
pub fn is_work(row: &ItemRow) -> bool {
    row.depth == Depth::Full && !matches!(row.kind, Some(NodeKind::Goal | NodeKind::Idea))
}

/// The raw issue type and the node kind of `issue` under `kinds`, for its full row.
///
/// - **Issue-types mode:** the raw type is the tracker's type name as spelt, mapped or not.
///   The node kind is the work kind the read resolved (`Issue::issue_type`); otherwise a goal
///   or an idea when the type name is the goal's or the idea's, ignoring ASCII case; otherwise
///   `None`.
/// - **Labels mode:** a work kind the read resolved gives its lower-case `tracker.kinds` key
///   and that kind. Otherwise a label equal to the goal's label, ignoring ASCII case, gives
///   `goal`, then one equal to the idea's gives `idea`. Otherwise both are `None`.
pub fn node_type(kinds: &Kinds, issue: &Issue) -> (Option<String>, Option<NodeKind>) {
    let is = |entry: Option<&str>, name: &str| entry.is_some_and(|e| e.eq_ignore_ascii_case(name));
    let work = issue.issue_type.map(NodeKind::from);
    match kinds.source() {
        KindSource::IssueTypes => {
            let kind = work.or_else(|| {
                let name = issue.type_name.as_deref()?;
                if is(kinds.goal(), name) {
                    Some(NodeKind::Goal)
                } else if is(kinds.idea(), name) {
                    Some(NodeKind::Idea)
                } else {
                    None
                }
            });
            (issue.type_name.clone(), kind)
        }
        KindSource::Labels => {
            let labelled = |entry: Option<&str>| issue.labels.iter().any(|label| is(entry, label));
            let kind = work.or_else(|| {
                if labelled(kinds.goal()) {
                    Some(NodeKind::Goal)
                } else if labelled(kinds.idea()) {
                    Some(NodeKind::Idea)
                } else {
                    None
                }
            });
            (kind.map(|kind| kind.as_str().to_owned()), kind)
        }
    }
}

/// Whether a full read makes a full row: it is trusted, or the row it replaces was admitted.
/// [`diff`] decides by the same rule.
pub fn makes_full_row(trusted: bool, current: Option<&TrackedItem>) -> bool {
    trusted || current.is_some_and(|item| item.row.admitted)
}

/// What to write to a node row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowWrite {
    /// Nothing.
    Unchanged,
    /// A new row.
    Insert(ItemRow),
    /// The row, replaced whole.
    Update(ItemRow),
    /// The row stops being full. The store keeps it as a stub with `state` when an edge points
    /// at it, and deletes it otherwise (§4.3).
    Demote { state: ItemState },
}

/// What [`diff`] gives for one row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeChange {
    /// The row write.
    pub row: RowWrite,
    /// The row's new outgoing edges, replacing the old ones whole (D6); `None` when they stay.
    pub edges: Option<BTreeSet<Edge>>,
    /// The causes for a `replan` of the row's number.
    pub causes: BTreeSet<ReplanCause>,
}

impl NodeChange {
    fn none() -> Self {
        Self {
            row: RowWrite::Unchanged,
            edges: None,
            causes: BTreeSet::new(),
        }
    }
}

/// What the read makes of the row.
#[expect(
    clippy::large_enum_variant,
    reason = "a row is the usual outcome, moved once into the row write"
)]
enum Next {
    /// No row, before or after.
    Nothing,
    /// The row and its outgoing edges.
    Row(ItemRow, BTreeSet<Edge>),
    /// The full row ends; see [`RowWrite::Demote`].
    Demote(ItemState),
}

/// The row a read makes of `current`.
fn next(current: Option<&TrackedItem>, observed: &Observed) -> Next {
    let with_state = |item: &TrackedItem, state| {
        let row = ItemRow {
            state,
            ..item.row.clone()
        };
        Next::Row(row, item.outgoing())
    };
    match observed {
        Observed::Issue(read) => {
            let admitted = current.is_some_and(|item| item.row.admitted);
            if makes_full_row(read.trusted, current) {
                let mut labels = read.labels.clone();
                labels.sort();
                labels.dedup();
                let mut tracker = read.tracker.clone();
                tracker.assignees.sort();
                tracker
                    .assignees
                    .dedup_by(|later, earlier| later.login == earlier.login);
                let row = ItemRow {
                    key: read.key.clone(),
                    depth: Depth::Full,
                    state: read.state,
                    issue_type: read.issue_type.clone(),
                    kind: read.kind,
                    labels,
                    provenance: Some(read.provenance.clone()),
                    unread_blockers: read.unread_blockers,
                    admissible: admissible(read.trusted, read.kind),
                    admitted,
                    tracker: Some(tracker),
                };
                let project = read.key.project();
                let blockers = read.blockers.iter().map(|dependency| {
                    ItemKey::new(
                        project.clone(),
                        dependency.repository.clone(),
                        dependency.number.clone(),
                    )
                });
                return Next::Row(row, item_graph::outgoing(read.parent.as_ref(), blockers));
            }
            match current {
                None => Next::Nothing,
                Some(item) if item.row.depth == Depth::Full => Next::Demote(read.state),
                Some(item) => with_state(item, read.state),
            }
        }
        Observed::Stub { state, .. } => match current {
            None => Next::Nothing,
            Some(item) => with_state(item, *state),
        },
    }
}

/// Compares `current`, the row the store holds for an issue (or `None`), with `observed`, a
/// fresh read of the same issue, and gives the row write, the outgoing edges and the causes.
///
/// `has_queue_item` says whether the issue's number has a work item on the queue, an
/// `external` one included.
///
/// - A full read makes a full row when it is trusted or the row is admitted, with
///   [`admissible`] over the read and `admitted` kept. Otherwise it writes nothing for a new
///   row, demotes a full row, and updates a stub's state. A state-only read updates the state
///   of an existing row and writes nothing for a new one: the store creates stubs (§4.3).
/// - Only the row's outgoing edges are written, replaced whole (D6); `edges` is `None` when
///   they stay.
/// - Causes are given only for a relevant row: admissible before or after, admitted, or with a
///   queue work item. A change of admission gives `Admissible` or `Inadmissible` (a new row
///   starts inadmissible). A change of open state gives `Closed` or `Reopened` on a full row,
///   and `BlockerStateChanged` on a stub. A kind change between full rows gives
///   `KindChanged`, changed blocker targets or a changed count of blockers the read could
///   not list `BlockersChanged`, and a changed parent `ParentChanged`. Labels or the tracker
///   fields alone give none (an `Update` with no cause), and no cause is given for any other
///   row.
pub fn diff(
    current: Option<&TrackedItem>,
    observed: &Observed,
    has_queue_item: bool,
) -> NodeChange {
    let old_edges = current.map(TrackedItem::outgoing).unwrap_or_default();
    // The state after the read, the row (`None` once demoted), and its outgoing edges.
    let (state, after, new_edges) = match next(current, observed) {
        Next::Nothing => return NodeChange::none(),
        Next::Row(row, edges) => (row.state, Some(row), edges),
        Next::Demote(state) => (state, None, BTreeSet::new()),
    };
    let row = match (&after, current) {
        (None, _) => RowWrite::Demote { state },
        (Some(after), None) => RowWrite::Insert(after.clone()),
        (Some(after), Some(item)) if item.row == *after => RowWrite::Unchanged,
        (Some(after), Some(_)) => RowWrite::Update(after.clone()),
    };
    let after = after.as_ref();
    let edges = (new_edges != old_edges).then(|| new_edges.clone());

    let before = current.map(|item| &item.row);
    let was_admissible = before.is_some_and(|row| row.admissible);
    let is_admissible = after.is_some_and(|row| row.admissible);
    let admitted = before.is_some_and(|row| row.admitted);
    let mut causes = BTreeSet::new();
    if !(was_admissible || is_admissible || admitted || has_queue_item) {
        return NodeChange { row, edges, causes };
    }

    if was_admissible != is_admissible {
        causes.insert(if is_admissible {
            ReplanCause::Admissible
        } else {
            ReplanCause::Inadmissible
        });
    }
    if let Some(before) = before {
        if before.state.counts_open() != state.counts_open() {
            let full =
                before.depth == Depth::Full || after.is_some_and(|row| row.depth == Depth::Full);
            causes.insert(match (full, state.counts_open()) {
                (false, _) => ReplanCause::BlockerStateChanged,
                (true, true) => ReplanCause::Reopened,
                (true, false) => ReplanCause::Closed,
            });
        }
        if let Some(after) = after
            && before.depth == Depth::Full
            && after.depth == Depth::Full
            && before.kind != after.kind
        {
            causes.insert(ReplanCause::KindChanged);
        }
    }
    let delta = EdgeDelta::between(&old_edges, &new_edges);
    let parent_changed = delta.parent_changed();
    let old_unread = before.map_or(0, |row| row.unread_blockers);
    let new_unread = after.map_or(0, |row| row.unread_blockers);
    if delta.blockers_changed() || old_unread != new_unread {
        causes.insert(ReplanCause::BlockersChanged {
            added: delta.added,
            removed: delta.removed,
        });
    }
    if parent_changed {
        causes.insert(ReplanCause::ParentChanged);
    }
    NodeChange { row, edges, causes }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPO: &str = "mintswarm/mintswarm";

    fn project() -> ProjectId {
        ProjectId("p".to_owned())
    }

    fn key(issue: u64) -> ItemKey {
        ItemKey::new(project(), REPO, IssueNumber(issue))
    }

    fn login(name: &str) -> Login {
        Login(name.to_owned())
    }

    fn provenance() -> ItemProvenance {
        ItemProvenance {
            author: login("zmij"),
            author_is_bot: false,
            surface: Surface::Tracker,
            owner: Some(login("zmij")),
        }
    }

    fn dependency(issue: u64) -> Dependency {
        Dependency {
            repository: REPO.to_owned(),
            number: IssueNumber(issue),
            open: true,
        }
    }

    /// A trusted, open Implementation read of #1 with no edges.
    fn read() -> ObservedIssue {
        ObservedIssue {
            key: key(1),
            state: ItemState::Open,
            issue_type: Some("Task".to_owned()),
            kind: Some(NodeKind::Implementation),
            labels: vec!["b".to_owned(), "a".to_owned()],
            provenance: provenance(),
            trusted: true,
            blockers: Vec::new(),
            unread_blockers: 0,
            parent: None,
            tracker: tracker(),
        }
    }

    /// The tracker fields of [`read`]: a title, a person assignee and an update time.
    fn tracker() -> TrackerFields {
        TrackerFields {
            title: "Title".to_owned(),
            short_title: None,
            msw_state: None,
            assignees: vec![Assignee {
                login: login("zmij"),
                bot: false,
            }],
            updated_at: Some(SystemTime::UNIX_EPOCH),
            closed_at: None,
        }
    }

    /// The tracked item the store holds after writing what `diff` gave for `read`, with
    /// `admitted` set as given.
    fn stored(read: &ObservedIssue, admitted: bool) -> TrackedItem {
        let change = diff(None, &Observed::Issue(read.clone()), false);
        let RowWrite::Insert(mut row) = change.row else {
            panic!("a trusted read inserts a row");
        };
        row.admitted = admitted;
        TrackedItem {
            row,
            parent: read.parent.clone(),
            blockers: read
                .blockers
                .iter()
                .map(|dependency| Blocker {
                    key: ItemKey::new(
                        project(),
                        dependency.repository.clone(),
                        dependency.number.clone(),
                    ),
                    state: ItemState::from_open(dependency.open),
                    depth: Depth::Stub,
                })
                .collect(),
            children: BTreeSet::new(),
            blocking: BTreeSet::new(),
        }
    }

    fn stub(issue: u64, state: ItemState) -> TrackedItem {
        TrackedItem {
            row: ItemRow {
                key: key(issue),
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
            },
            parent: None,
            blockers: Vec::new(),
            children: BTreeSet::from([key(10)]),
            blocking: BTreeSet::from([key(11)]),
        }
    }

    fn causes<const N: usize>(causes: [ReplanCause; N]) -> BTreeSet<ReplanCause> {
        BTreeSet::from(causes)
    }

    #[test]
    fn counts_open_by_state() {
        assert!(ItemState::Open.counts_open());
        assert!(ItemState::Unknown.counts_open());
        assert!(!ItemState::Closed.counts_open());
        assert!(!ItemState::Gone.counts_open());
        assert_eq!(ItemState::from_open(true), ItemState::Open);
        assert_eq!(ItemState::from_open(false), ItemState::Closed);
    }

    #[test]
    fn item_key_folds_the_repository() {
        let key = ItemKey::new(project(), "MintSwarm/MintSwarm", IssueNumber(7));
        assert_eq!(key.repository(), REPO);
        assert_eq!(key, ItemKey::new(project(), REPO, IssueNumber(7)));
        assert_eq!(key.project(), &project());
        assert_eq!(key.issue(), &IssueNumber(7));
    }

    #[test]
    fn names_are_stable() {
        assert_eq!(Depth::Stub.as_str(), "stub");
        assert_eq!(ItemState::Unknown.as_str(), "unknown");
        assert_eq!(Surface::Plane.as_str(), "plane");
        assert_eq!(EdgeKind::BlockedBy.as_str(), "blocked_by");
        let names: Vec<_> = NodeKind::ALL.iter().map(|kind| kind.as_str()).collect();
        assert_eq!(names, ["design", "plan", "implementation", "goal", "idea"]);
    }

    #[test]
    fn admissible_needs_trust_and_a_work_kind() {
        for kind in [
            IssueType::Design,
            IssueType::Plan,
            IssueType::Implementation,
        ] {
            let node = NodeKind::from(kind);
            assert_eq!(node.work(), Some(kind));
            assert!(admissible(true, Some(node)));
            assert!(!admissible(false, Some(node)));
        }
        for kind in [NodeKind::Goal, NodeKind::Idea] {
            assert_eq!(kind.work(), None);
            assert!(!admissible(true, Some(kind)), "{kind}");
            assert!(!admissible(false, Some(kind)), "{kind}");
        }
        assert!(!admissible(true, None));
        assert!(!admissible(false, None));
    }

    #[test]
    fn is_work_is_false_only_for_goal_idea_and_stubs() {
        let full = |kind| ItemRow {
            depth: Depth::Full,
            kind,
            ..stub(1, ItemState::Open).row
        };
        for kind in [
            None,
            Some(NodeKind::Design),
            Some(NodeKind::Plan),
            Some(NodeKind::Implementation),
        ] {
            assert!(is_work(&full(kind)), "{kind:?}");
        }
        assert!(!is_work(&full(Some(NodeKind::Goal))));
        assert!(!is_work(&full(Some(NodeKind::Idea))));
        assert!(!is_work(&stub(1, ItemState::Open).row));
    }

    /// An issue with GitHub type `type_name`, the kind `issue_type` and `labels`.
    fn typed(type_name: Option<&str>, issue_type: Option<IssueType>, labels: &[&str]) -> Issue {
        Issue {
            number: IssueNumber(1),
            title: String::new(),
            body: String::new(),
            state: "open".to_owned(),
            labels: labels.iter().map(|label| (*label).to_owned()).collect(),
            issue_type,
            type_name: type_name.map(str::to_owned),
            author: login("zmij"),
            author_is_bot: false,
            url: String::new(),
            state_reason: None,
            sub_issues: 0,
            blocked_by: 0,
            assignees: Vec::new(),
            updated_at: None,
            closed_at: None,
        }
    }

    #[test]
    fn node_type_in_issue_types_mode() {
        let names = [(IssueType::Implementation, "Task".to_owned())];
        let kinds = Kinds::issue_types(names.clone())
            .with_goal("Goal".to_owned())
            .with_idea("Idea".to_owned());
        let task = typed(Some("Task"), Some(IssueType::Implementation), &[]);
        assert_eq!(
            node_type(&kinds, &task),
            (Some("Task".to_owned()), Some(NodeKind::Implementation))
        );
        for (name, kind) in [("Goal", NodeKind::Goal), ("idea", NodeKind::Idea)] {
            assert_eq!(
                node_type(&kinds, &typed(Some(name), None, &[])),
                (Some(name.to_owned()), Some(kind)),
                "{name}"
            );
        }
        assert_eq!(
            node_type(&kinds, &typed(Some("Triage"), None, &[])),
            (Some("Triage".to_owned()), None)
        );
        assert_eq!(
            node_type(&kinds, &typed(None, None, &["goal"])),
            (None, None)
        );

        let no_goal = Kinds::issue_types(names);
        assert_eq!(
            node_type(&no_goal, &typed(Some("Goal"), None, &[])),
            (Some("Goal".to_owned()), None)
        );
    }

    #[test]
    fn node_type_in_labels_mode() {
        let kinds = Kinds::labels([(IssueType::Plan, "kind:plan".to_owned())])
            .with_goal("kind:goal".to_owned())
            .with_idea("kind:idea".to_owned());
        let cases = [
            (&["Kind:Goal"][..], Some(NodeKind::Goal)),
            (&["bug", "kind:idea"][..], Some(NodeKind::Idea)),
            (&["kind:idea", "kind:goal"][..], Some(NodeKind::Goal)),
            (&["bug"][..], None),
            (&[][..], None),
        ];
        for (labels, kind) in cases {
            assert_eq!(
                node_type(&kinds, &typed(Some("Goal"), None, labels)),
                (kind.map(|kind| kind.as_str().to_owned()), kind),
                "{labels:?}"
            );
        }
        let plan = typed(None, Some(IssueType::Plan), &["kind:goal", "kind:plan"]);
        assert_eq!(
            node_type(&kinds, &plan),
            (Some("plan".to_owned()), Some(NodeKind::Plan)),
            "a work label wins over the goal label"
        );
    }

    #[test]
    fn new_trusted_typed_issue_is_inserted_admissible() {
        let change = diff(None, &Observed::Issue(read()), false);
        let RowWrite::Insert(row) = &change.row else {
            panic!("expected an insert, got {:?}", change.row);
        };
        assert_eq!(row.depth, Depth::Full);
        assert_eq!(row.state, ItemState::Open);
        assert_eq!(row.issue_type.as_deref(), Some("Task"));
        assert_eq!(row.kind, Some(NodeKind::Implementation));
        assert_eq!(row.labels, ["a", "b"]);
        assert_eq!(row.provenance, Some(provenance()));
        assert!(row.admissible);
        assert!(!row.admitted);
        assert_eq!(change.edges, None);
        assert_eq!(change.causes, causes([ReplanCause::Admissible]));

        let with_edges = ObservedIssue {
            parent: Some(key(2)),
            blockers: vec![dependency(3)],
            ..read()
        };
        let change = diff(None, &Observed::Issue(with_edges), false);
        assert!(matches!(change.row, RowWrite::Insert(ref row) if row.admissible));
        assert_eq!(
            change.edges,
            Some(BTreeSet::from([
                Edge {
                    kind: EdgeKind::Parent,
                    to: key(2)
                },
                Edge {
                    kind: EdgeKind::BlockedBy,
                    to: key(3)
                },
            ]))
        );
        assert!(change.causes.contains(&ReplanCause::Admissible));
    }

    #[test]
    fn untrusted_new_issue_writes_nothing() {
        let untrusted = ObservedIssue {
            trusted: false,
            ..read()
        };
        assert_eq!(
            diff(None, &Observed::Issue(untrusted), true),
            NodeChange::none()
        );
        let stub = Observed::Stub {
            key: key(1),
            state: ItemState::Open,
        };
        assert_eq!(diff(None, &stub, true), NodeChange::none());
    }

    #[test]
    fn unchanged_read_writes_nothing() {
        let edged = ObservedIssue {
            parent: Some(key(2)),
            blockers: vec![dependency(3), dependency(4)],
            ..read()
        };
        let idea = ObservedIssue {
            issue_type: Some("Idea".to_owned()),
            kind: Some(NodeKind::Idea),
            ..edged.clone()
        };
        for (read, admitted) in [(edged, true), (idea, false)] {
            let current = stored(&read, admitted);
            let reordered = ObservedIssue {
                labels: vec!["a".to_owned(), "b".to_owned(), "a".to_owned()],
                ..read
            };
            assert_eq!(
                diff(Some(&current), &Observed::Issue(reordered), true),
                NodeChange::none()
            );
        }

        let stub = stub(5, ItemState::Closed);
        let observed = Observed::Stub {
            key: key(5),
            state: ItemState::Closed,
        };
        assert_eq!(diff(Some(&stub), &observed, true), NodeChange::none());
    }

    #[test]
    fn label_change_gives_no_cause() {
        let current = stored(&read(), true);
        let relabelled = ObservedIssue {
            labels: vec!["c".to_owned()],
            ..read()
        };
        let change = diff(Some(&current), &Observed::Issue(relabelled), true);
        let RowWrite::Update(row) = &change.row else {
            panic!("expected an update, got {:?}", change.row);
        };
        assert_eq!(row.labels, ["c"]);
        assert!(row.admitted, "diff keeps admitted");
        assert_eq!(change.edges, None);
        assert!(change.causes.is_empty());
    }

    /// The causes `diff` gives when `current`, read as `before`, is read as `after`.
    fn causes_of(
        current: &TrackedItem,
        after: ObservedIssue,
        has_queue_item: bool,
    ) -> BTreeSet<ReplanCause> {
        diff(Some(current), &Observed::Issue(after), has_queue_item).causes
    }

    #[test]
    fn changes_on_relevant_rows_give_causes() {
        // Admissible; admitted but inadmissible (no longer trusted); neither, with a queue item
        // (trusted, but an Idea).
        let relevances = [
            (read(), false, false),
            (
                ObservedIssue {
                    trusted: false,
                    ..read()
                },
                true,
                false,
            ),
            (
                ObservedIssue {
                    issue_type: Some("Idea".to_owned()),
                    kind: Some(NodeKind::Idea),
                    ..read()
                },
                false,
                true,
            ),
        ];
        for (base, admitted, queued) in relevances {
            let current = stored(
                &ObservedIssue {
                    trusted: true,
                    ..base.clone()
                },
                admitted,
            );
            let current = TrackedItem {
                row: ItemRow {
                    admissible: admissible(base.trusted, base.kind),
                    ..current.row
                },
                ..current
            };
            let context = format!("admitted {admitted}, queued {queued}");

            let closed = ObservedIssue {
                state: ItemState::Closed,
                ..base.clone()
            };
            assert_eq!(
                causes_of(&current, closed.clone(), queued),
                causes([ReplanCause::Closed]),
                "{context}"
            );
            let closed_item = TrackedItem {
                row: ItemRow {
                    state: ItemState::Closed,
                    ..current.row.clone()
                },
                ..current.clone()
            };
            assert_eq!(
                causes_of(&closed_item, base.clone(), queued),
                causes([ReplanCause::Reopened]),
                "{context}"
            );

            if admissible(true, base.kind) {
                let retyped = ObservedIssue {
                    kind: Some(NodeKind::Design),
                    ..base.clone()
                };
                assert_eq!(
                    causes_of(&current, retyped, queued),
                    causes([ReplanCause::KindChanged]),
                    "{context}"
                );
            }

            let trust_flipped = ObservedIssue {
                trusted: !base.trusted,
                ..base.clone()
            };
            let flipped = causes_of(&current, trust_flipped, queued);
            if admissible(true, base.kind) {
                let expected = if base.trusted {
                    ReplanCause::Inadmissible
                } else {
                    ReplanCause::Admissible
                };
                assert_eq!(flipped, causes([expected]), "{context}");
            } else {
                assert!(flipped.is_empty(), "{context}: an Idea stays inadmissible");
            }

            let blocked = ObservedIssue {
                blockers: vec![dependency(3)],
                ..base.clone()
            };
            assert_eq!(
                causes_of(&current, blocked.clone(), queued),
                causes([ReplanCause::BlockersChanged {
                    added: BTreeSet::from([key(3)]),
                    removed: BTreeSet::new(),
                }]),
                "{context}"
            );
            let blocked_item = TrackedItem {
                blockers: vec![Blocker {
                    key: key(3),
                    state: ItemState::Open,
                    depth: Depth::Stub,
                }],
                ..current.clone()
            };
            assert_eq!(
                causes_of(&blocked_item, base.clone(), queued),
                causes([ReplanCause::BlockersChanged {
                    added: BTreeSet::new(),
                    removed: BTreeSet::from([key(3)]),
                }]),
                "{context}"
            );

            let unlisted = ObservedIssue {
                unread_blockers: 1,
                ..base.clone()
            };
            assert_eq!(
                causes_of(&current, unlisted.clone(), queued),
                causes([ReplanCause::BlockersChanged {
                    added: BTreeSet::new(),
                    removed: BTreeSet::new(),
                }]),
                "{context}: an unlisted blocker appears"
            );
            let unlisted_item = TrackedItem {
                row: ItemRow {
                    unread_blockers: 1,
                    ..current.row.clone()
                },
                ..current.clone()
            };
            assert_eq!(
                causes_of(&unlisted_item, base.clone(), queued),
                causes([ReplanCause::BlockersChanged {
                    added: BTreeSet::new(),
                    removed: BTreeSet::new(),
                }]),
                "{context}: the unlisted blocker goes"
            );
            assert_eq!(
                causes_of(&unlisted_item, unlisted, queued),
                BTreeSet::new(),
                "{context}: the same unlisted count"
            );

            let parented = ObservedIssue {
                parent: Some(key(2)),
                ..base.clone()
            };
            assert_eq!(
                causes_of(&current, parented, queued),
                causes([ReplanCause::ParentChanged]),
                "{context}"
            );
        }
    }

    #[test]
    fn retyping_an_idea_with_a_queue_item_makes_it_admissible() {
        let idea = ObservedIssue {
            issue_type: Some("Idea".to_owned()),
            kind: Some(NodeKind::Idea),
            ..read()
        };
        let current = stored(&idea, false);
        assert_eq!(
            causes_of(&current, read(), true),
            causes([ReplanCause::Admissible, ReplanCause::KindChanged])
        );
    }

    #[test]
    fn changes_on_irrelevant_rows_give_none() {
        let idea = ObservedIssue {
            issue_type: Some("Idea".to_owned()),
            kind: Some(NodeKind::Idea),
            ..read()
        };
        let current = stored(&idea, false);
        let changes = [
            ObservedIssue {
                state: ItemState::Closed,
                ..idea.clone()
            },
            ObservedIssue {
                blockers: vec![dependency(3)],
                ..idea.clone()
            },
            ObservedIssue {
                parent: Some(key(2)),
                ..idea.clone()
            },
            ObservedIssue {
                unread_blockers: 1,
                ..idea.clone()
            },
            ObservedIssue {
                labels: vec!["c".to_owned()],
                ..idea.clone()
            },
        ];
        for change in changes {
            let result = diff(Some(&current), &Observed::Issue(change), false);
            assert!(
                matches!(result.row, RowWrite::Update(_)) || result.edges.is_some(),
                "the change is written"
            );
            assert!(result.causes.is_empty(), "{:?}", result.causes);
        }
    }

    #[test]
    fn state_change_within_one_open_class_gives_none() {
        let current = stored(
            &ObservedIssue {
                state: ItemState::Closed,
                ..read()
            },
            true,
        );
        let gone = ObservedIssue {
            state: ItemState::Gone,
            ..read()
        };
        let change = diff(Some(&current), &Observed::Issue(gone), true);
        assert!(matches!(change.row, RowWrite::Update(ref row) if row.state == ItemState::Gone));
        assert!(change.causes.is_empty());
    }

    #[test]
    fn stub_open_state_change_with_queue_item_gives_blocker_state_changed() {
        let current = stub(5, ItemState::Open);
        let reads = [
            Observed::Stub {
                key: key(5),
                state: ItemState::Closed,
            },
            Observed::Issue(ObservedIssue {
                key: key(5),
                state: ItemState::Closed,
                trusted: false,
                ..read()
            }),
        ];
        for observed in reads {
            let expected_row = RowWrite::Update(ItemRow {
                state: ItemState::Closed,
                ..current.row.clone()
            });
            let queued = diff(Some(&current), &observed, true);
            assert_eq!(queued.row, expected_row);
            assert_eq!(queued.edges, None);
            assert_eq!(queued.causes, causes([ReplanCause::BlockerStateChanged]));

            let unqueued = diff(Some(&current), &observed, false);
            assert_eq!(unqueued.row, expected_row);
            assert_eq!(unqueued.edges, None);
            assert!(unqueued.causes.is_empty());
        }
    }

    #[test]
    fn only_outgoing_edges_are_written() {
        let mut current = stored(
            &ObservedIssue {
                parent: Some(key(2)),
                blockers: vec![dependency(3)],
                ..read()
            },
            true,
        );
        current.children = BTreeSet::from([key(20), key(21)]);
        current.blocking = BTreeSet::from([key(30)]);
        let moved = ObservedIssue {
            parent: Some(key(4)),
            blockers: vec![
                Dependency {
                    repository: "MintSwarm/Other".to_owned(),
                    number: IssueNumber(5),
                    open: true,
                },
                dependency(3),
            ],
            ..read()
        };
        let change = diff(Some(&current), &Observed::Issue(moved), true);
        let other = ItemKey::new(project(), "mintswarm/other", IssueNumber(5));
        assert_eq!(
            change.edges,
            Some(BTreeSet::from([
                Edge {
                    kind: EdgeKind::Parent,
                    to: key(4)
                },
                Edge {
                    kind: EdgeKind::BlockedBy,
                    to: key(3)
                },
                Edge {
                    kind: EdgeKind::BlockedBy,
                    to: other.clone()
                },
            ]))
        );
        assert_eq!(
            change.causes,
            causes([
                ReplanCause::BlockersChanged {
                    added: BTreeSet::from([other]),
                    removed: BTreeSet::new(),
                },
                ReplanCause::ParentChanged,
            ])
        );
    }

    #[test]
    fn untrusted_full_row_is_demoted() {
        let edged = ObservedIssue {
            parent: Some(key(2)),
            blockers: vec![dependency(3)],
            ..read()
        };
        let current = stored(&edged, false);
        let untrusted = ObservedIssue {
            trusted: false,
            ..edged
        };
        let change = diff(Some(&current), &Observed::Issue(untrusted), false);
        assert_eq!(
            change.row,
            RowWrite::Demote {
                state: ItemState::Open
            }
        );
        assert_eq!(change.edges, Some(BTreeSet::new()));
        assert_eq!(
            change.causes,
            causes([
                ReplanCause::Inadmissible,
                ReplanCause::BlockersChanged {
                    added: BTreeSet::new(),
                    removed: BTreeSet::from([key(3)]),
                },
                ReplanCause::ParentChanged,
            ])
        );
    }

    #[test]
    fn admitted_row_stays_full_when_untrusted() {
        let current = stored(&read(), true);
        let untrusted = ObservedIssue {
            trusted: false,
            ..read()
        };
        let change = diff(Some(&current), &Observed::Issue(untrusted), false);
        let RowWrite::Update(row) = &change.row else {
            panic!("expected an update, got {:?}", change.row);
        };
        assert_eq!(row.depth, Depth::Full);
        assert!(!row.admissible);
        assert!(row.admitted);
        assert_eq!(change.causes, causes([ReplanCause::Inadmissible]));
    }

    #[test]
    fn number_keys_and_the_reconcile_payload_round_trip() {
        let key = ItemKey::new(project(), "O/R", IssueNumber(12));
        assert_eq!(reconcile_key(&key), "reconcile:p:o/r#12");
        assert_eq!(replan_key(&key), "replan:p:o/r#12");
        let payload = serde_json::Value::Object(reconcile_payload(&key));
        assert_eq!(
            reconcile_target(&project(), &IssueNumber(12), &payload),
            Some(key)
        );
        assert_eq!(
            reconcile_target(&project(), &IssueNumber(12), &serde_json::json!({})),
            None
        );
    }

    #[test]
    fn replan_causes_round_trip() {
        let other = ItemKey::new(project(), "other/repo", IssueNumber(5));
        let all = causes([
            ReplanCause::Admissible,
            ReplanCause::Inadmissible,
            ReplanCause::Closed,
            ReplanCause::Reopened,
            ReplanCause::BlockersChanged {
                added: BTreeSet::from([key(2), other.clone()]),
                removed: BTreeSet::from([key(3)]),
            },
            ReplanCause::BlockerStateChanged,
            ReplanCause::ParentChanged,
            ReplanCause::ChildrenChanged,
            ReplanCause::KindChanged,
        ]);
        let payload = ReplanCause::payload(&key(1), &all);
        assert_eq!(payload["repository"], REPO);
        assert_eq!(payload["blocker_added:other/repo#5"], true);
        assert_eq!(ReplanCause::from_payload(&payload, &project()), Some(all));
        let empty = causes([ReplanCause::BlockersChanged {
            added: BTreeSet::new(),
            removed: BTreeSet::new(),
        }]);
        let payload = ReplanCause::payload(&key(1), &empty);
        assert_eq!(ReplanCause::from_payload(&payload, &project()), Some(empty));
        let mut unknown = payload;
        unknown.insert("surprise".to_owned(), true.into());
        assert_eq!(ReplanCause::from_payload(&unknown, &project()), None);
    }

    #[test]
    fn a_shallow_merge_of_replan_payloads_is_the_union_of_their_causes() {
        let first = causes([
            ReplanCause::Admissible,
            ReplanCause::BlockersChanged {
                added: BTreeSet::from([key(2)]),
                removed: BTreeSet::new(),
            },
        ]);
        let second = causes([
            ReplanCause::BlockerStateChanged,
            ReplanCause::BlockersChanged {
                added: BTreeSet::from([key(3)]),
                removed: BTreeSet::from([key(4)]),
            },
        ]);
        let mut merged = ReplanCause::payload(&key(1), &first);
        merged.extend(ReplanCause::payload(&key(1), &second));
        assert_eq!(
            ReplanCause::from_payload(&merged, &project()),
            Some(causes([
                ReplanCause::Admissible,
                ReplanCause::BlockerStateChanged,
                ReplanCause::BlockersChanged {
                    added: BTreeSet::from([key(2), key(3)]),
                    removed: BTreeSet::from([key(4)]),
                },
            ]))
        );
    }

    fn assignee(name: &str, bot: bool) -> Assignee {
        Assignee {
            login: login(name),
            bot,
        }
    }

    #[test]
    fn a_full_read_stores_the_tracker_fields() {
        let unsorted = ObservedIssue {
            tracker: TrackerFields {
                short_title: Some("Short".to_owned()),
                msw_state: Some("planning".to_owned()),
                assignees: vec![
                    assignee("zmij", false),
                    assignee("bee[bot]", true),
                    assignee("zmij", false),
                ],
                closed_at: Some(SystemTime::UNIX_EPOCH),
                ..tracker()
            },
            ..read()
        };
        let change = diff(None, &Observed::Issue(unsorted), false);
        let RowWrite::Insert(row) = &change.row else {
            panic!("expected an insert, got {:?}", change.row);
        };
        let fields = row
            .tracker
            .as_ref()
            .expect("a full row holds tracker fields");
        assert_eq!(fields.title, "Title");
        assert_eq!(fields.short_title.as_deref(), Some("Short"));
        assert_eq!(fields.msw_state.as_deref(), Some("planning"));
        assert_eq!(
            fields.assignees,
            [assignee("bee[bot]", true), assignee("zmij", false)]
        );
        assert_eq!(fields.updated_at, Some(SystemTime::UNIX_EPOCH));
        assert_eq!(fields.closed_at, Some(SystemTime::UNIX_EPOCH));
        assert!(fields.person_assigned());
    }

    #[test]
    fn a_tracker_only_change_is_an_update_with_no_cause() {
        let changes: [fn(&mut TrackerFields); 6] = [
            |fields| fields.title = "Retitled".to_owned(),
            |fields| fields.assignees.push(assignee("other", false)),
            |fields| {
                fields.updated_at = Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1))
            },
            |fields| fields.closed_at = Some(SystemTime::UNIX_EPOCH),
            |fields| fields.msw_state = Some("planning".to_owned()),
            |fields| fields.short_title = Some("Short".to_owned()),
        ];
        for admitted in [false, true] {
            let current = stored(&read(), admitted);
            for (index, change) in changes.iter().enumerate() {
                let mut fields = tracker();
                change(&mut fields);
                let changed = ObservedIssue {
                    tracker: fields.clone(),
                    ..read()
                };
                let result = diff(Some(&current), &Observed::Issue(changed), true);
                let RowWrite::Update(row) = &result.row else {
                    panic!("change {index}: expected an update, got {:?}", result.row);
                };
                assert_eq!(row.tracker.as_ref().map(|t| &t.title), Some(&fields.title));
                assert!(
                    result.causes.is_empty(),
                    "change {index}: {:?}",
                    result.causes
                );
                assert_eq!(result.edges, None, "change {index}");
            }
        }
    }

    #[test]
    fn stubs_and_demotions_hold_no_tracker_fields() {
        let open_stub = stub(5, ItemState::Open);
        let read_stub = Observed::Stub {
            key: key(5),
            state: ItemState::Closed,
        };
        let RowWrite::Update(row) = diff(Some(&open_stub), &read_stub, false).row else {
            panic!("a stub's state change updates it");
        };
        assert_eq!(row.tracker, None);

        let untrusted = ObservedIssue {
            key: key(5),
            state: ItemState::Closed,
            trusted: false,
            ..read()
        };
        let RowWrite::Update(row) =
            diff(Some(&open_stub), &Observed::Issue(untrusted.clone()), false).row
        else {
            panic!("an untrusted read of a stub updates its state");
        };
        assert_eq!(row.tracker, None);

        let full = stored(&read(), false);
        let demoting = ObservedIssue {
            trusted: false,
            ..read()
        };
        assert!(matches!(
            diff(Some(&full), &Observed::Issue(demoting), false).row,
            RowWrite::Demote { .. }
        ));
    }

    #[test]
    fn makes_full_row_matches_next() {
        let admitted = stored(&read(), true);
        let plain = stored(&read(), false);
        let open_stub = stub(1, ItemState::Open);
        for trusted in [false, true] {
            for current in [None, Some(&admitted), Some(&plain), Some(&open_stub)] {
                let observed = Observed::Issue(ObservedIssue { trusted, ..read() });
                let full = match diff(current, &observed, false).row {
                    RowWrite::Insert(row) | RowWrite::Update(row) => row.depth == Depth::Full,
                    RowWrite::Unchanged => {
                        current.is_some_and(|item| item.row.depth == Depth::Full)
                    }
                    RowWrite::Demote { .. } => false,
                };
                assert_eq!(
                    makes_full_row(trusted, current),
                    full,
                    "trusted {trusted}, current {current:?}"
                );
            }
        }
    }
}
