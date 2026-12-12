//! The `reconcile` handler: re-reads one tracker number into the work-item DAG and enqueues the
//! `replan` jobs the change calls for (design §5.2 and §7.2 of #831).
//!
//! A `reconcile` job is a per-number service job, keyed `reconcile:<project>:<repository>#<issue>`
//! ([`item_dag::reconcile_key`]), whose payload names the repository
//! ([`item_dag::reconcile_payload`]). A run:
//!
//! 1. **Settings.** Takes the project's loaded [`AdmissionSettings`]. Until they load it fails
//!    as transient, waiting at least [`TRANSIENT_RETRY_MIN`], before any read or write, so a
//!    project is never judged without them (D4).
//! 2. **Reads, outside any lock.** For a number in the project's repository: the issue itself,
//!    then its blockers and its parent, and the parent's state when the DAG has no row for it.
//!    An issue the tracker does not find is `gone`. For a number in another repository, which
//!    the project's tracker cannot read, the state comes from the blockers read of the
//!    lowest-keyed row it blocks. A rate limit fails the attempt as
//!    `ATTEMPT_OUTCOME_KIND_THROTTLED`, with the host's wait; any other error fails it.
//! 3. **Write, under the lock.** One `LockedTx` of the job queue: it re-reads the row and its
//!    parent, resolves the owner (D5), judges trust, applies [`diff`], writes the row, its edges
//!    and stubs and its bookkeeping, refreshes the stubs in other repositories the blockers read
//!    shows changed, and coalesces one `replan` per number the change concerns. The DAG write,
//!    the `replan` upserts and `NOTIFY msw_jobs` commit together, and an error rolls all of them
//!    back (D7).
//!
//! A run that finds nothing changed only stamps the row's `reconciled_at` and enqueues nothing.
//! A job that runs out of retries is re-opened [`PENDING_RETRY`] later, since no escalation can
//! be raised for it.

pub mod github;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use mintswarm_domain::field::FieldError;
use mintswarm_domain::ids::{IssueNumber, ProjectId};
use mintswarm_domain::item_dag::{
    self, Depth, Edge, EdgeKind, ItemKey, ItemProvenance, ItemState, Observed, ObservedIssue,
    ReplanCause, RowWrite, Surface, TrackerFields, diff,
};
use mintswarm_domain::queue::RetryClass;
use mintswarm_domain::tracker::{
    Collaborators, Dependency, Direction, Issue, Issues, Links, Login, ParentIssue,
};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AttemptFailure, Job, JobScope, NewJob, NewJobScope, ServiceScope,
};
use mintswarm_proto::job::v1::{Executor, JobKind};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use mintswarm_proto::watch::v1::ActorClass;
use mintswarm_rules::approver::item_owner;
use serde_json::{Value, json};

use super::{Done, HandlerFuture, PlaneJobHandler};
use crate::item_dag::postgres::PgTrackedItems;
use crate::item_dag::{
    Bookkeeping, ItemDag, ItemWrite, Mark, PgItemDag, StoredItem, TrackedItems, TrackedItemsError,
};
use crate::queue::{LockedTx, PgJobQueue, PgJobQueueError, TxError, TxFailure};
use crate::state_sync::queue::PENDING_RETRY;
use crate::tracker::{ReadFailure, ReadFailureKind};
use crate::watch::{
    AdmissionLookup, AdmissionSettings, ProjectAdmission, ProjectSenders, SenderClasses,
    TRANSIENT_RETRY_MIN,
};

/// The tracker reads a `reconcile` run makes, for the repository it names, with the project's
/// loaded admission settings.
pub trait ReconcileReads: Send + Sync {
    /// The reads' error, which tells a missing issue and a rate limit apart.
    type Error: ReadFailure + std::error::Error + Send + Sync + 'static;

    /// The issue's fields, without its comments.
    fn read_issue(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        issue: IssueNumber,
    ) -> impl Future<Output = Result<Issue, Self::Error>> + Send;

    /// The issues that block it.
    fn read_blockers(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        issue: IssueNumber,
    ) -> impl Future<Output = Result<Vec<Dependency>, Self::Error>> + Send;

    /// Its parent, if any.
    fn read_parent(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        issue: IssueNumber,
    ) -> impl Future<Output = Result<Option<ParentIssue>, Self::Error>> + Send;

    /// The raw values of the organisation issue fields `names` on the issue, one per name and
    /// in order, each `None` when unset; one read of its field values.
    fn read_named_fields(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        issue: IssueNumber,
        names: &[String],
    ) -> impl Future<Output = Result<Vec<Option<String>>, FieldError>> + Send;
}

/// A tracker's read of organisation issue fields by name, for [`TrackerReads`].
pub trait NamedFieldReads: Send + Sync {
    /// The raw values of the fields `names` on `issue`, one per name and in order, each `None`
    /// when unset.
    fn read_named_fields(
        &self,
        issue: IssueNumber,
        names: &[String],
    ) -> impl Future<Output = Result<Vec<Option<String>>, FieldError>> + Send;
}

/// [`ReconcileReads`] over one repository's tracker, whatever repository and settings the run
/// names.
#[derive(Debug)]
pub struct TrackerReads<T> {
    tracker: Arc<T>,
}

impl<T> TrackerReads<T> {
    /// The reads of `tracker`.
    pub fn new(tracker: Arc<T>) -> Self {
        Self { tracker }
    }
}

impl<T> ReconcileReads for TrackerReads<T>
where
    T: Issues + Links + Collaborators + NamedFieldReads,
    T::Error: ReadFailure,
{
    type Error = T::Error;

    async fn read_issue(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        issue: IssueNumber,
    ) -> Result<Issue, T::Error> {
        Ok(self.tracker.read_issue(issue, None).await?.issue)
    }

    async fn read_blockers(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        issue: IssueNumber,
    ) -> Result<Vec<Dependency>, T::Error> {
        self.tracker
            .read_dependencies(issue, Direction::BlockedBy)
            .await
    }

    async fn read_parent(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        issue: IssueNumber,
    ) -> Result<Option<ParentIssue>, T::Error> {
        self.tracker.read_parent(issue).await
    }

    async fn read_named_fields(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        issue: IssueNumber,
        names: &[String],
    ) -> Result<Vec<Option<String>>, FieldError> {
        self.tracker.read_named_fields(issue, names).await
    }
}

/// The handler of `reconcile`.
pub struct Reconcile<R> {
    queue: PgJobQueue,
    dag: PgItemDag,
    reads: Arc<R>,
    admission: ProjectAdmission,
    senders: ProjectSenders,
    repositories: Arc<HashMap<ProjectId, String>>,
}

impl<R> std::fmt::Debug for Reconcile<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reconcile")
            .field("queue", &self.queue)
            .field("dag", &self.dag)
            .field("repositories", &self.repositories)
            .finish_non_exhaustive()
    }
}

impl<R> Clone for Reconcile<R> {
    fn clone(&self) -> Self {
        Self {
            queue: self.queue.clone(),
            dag: self.dag.clone(),
            reads: Arc::clone(&self.reads),
            admission: self.admission.clone(),
            senders: self.senders.clone(),
            repositories: Arc::clone(&self.repositories),
        }
    }
}

impl<R: ReconcileReads + 'static> Reconcile<R> {
    /// The handler that writes `dag` and `queue`, which share one database, reading the tracker
    /// through `reads`. `admission` gives each project's loaded settings, `senders` classes
    /// authors by the project their repository routes to, and `repositories` names the
    /// repository whose issues each project tracks (`owner/name`, in any case).
    ///
    /// Each repository is folded to ASCII lower case here, once, as an [`ItemKey`]'s repository
    /// is, so every comparison of a key with the project's repository sees one spelling.
    pub fn new(
        queue: PgJobQueue,
        dag: PgItemDag,
        reads: Arc<R>,
        admission: ProjectAdmission,
        senders: ProjectSenders,
        repositories: HashMap<ProjectId, String>,
    ) -> Self {
        let repositories = repositories
            .into_iter()
            .map(|(project, repository)| (project, repository.to_ascii_lowercase()))
            .collect();
        Self {
            queue,
            dag,
            reads,
            admission,
            senders,
            repositories: Arc::new(repositories),
        }
    }

    /// Runs the `reconcile` job `job`; see the module documentation.
    async fn reconcile(&self, job: &Job) -> Result<Done, AttemptFailure> {
        let JobScope::Service(ServiceScope {
            project,
            issue: Some(issue),
        }) = &job.scope
        else {
            return Err(AttemptFailure::failed());
        };
        let key = item_dag::reconcile_target(project, issue, &job.payload)
            .ok_or_else(AttemptFailure::failed)?;
        let own = self
            .repositories
            .get(project)
            .ok_or_else(AttemptFailure::failed)?;
        let AdmissionLookup::Loaded(settings) = self.admission.get(project) else {
            // Transient: the trust loop retries the load at least this often, so the attempts
            // outlast a lagging load.
            return Err(AttemptFailure {
                outcome: AttemptOutcomeKind::Failed,
                retry_after: Some(TRANSIENT_RETRY_MIN),
                class: RetryClass::Retryable,
            });
        };
        let read = self.read(&key, own, &settings).await?;
        let tx = self
            .queue
            .begin_locked()
            .await
            .map_err(|_| AttemptFailure::failed())?;
        let result = self.write(&tx, &key, own, &settings, read).await;
        let replans = tx
            .finish(result)
            .await
            .map_err(|_| AttemptFailure::failed())?;
        Ok(Done {
            usage: json!({ "replans": replans }),
            ..Done::default()
        })
    }

    /// The tracker reads of `key`, outside any lock.
    async fn read(
        &self,
        key: &ItemKey,
        own: &str,
        settings: &AdmissionSettings,
    ) -> Result<Read, AttemptFailure> {
        if key.repository() != own {
            return self.read_foreign(key, own, settings).await;
        }
        let issue = match self
            .reads
            .read_issue(own, settings, key.issue().clone())
            .await
        {
            Ok(issue) => issue,
            Err(error) if error.read_failure() == ReadFailureKind::NotFound => {
                return Ok(Read::Gone);
            }
            Err(error) => return Err(failure(&error)),
        };
        let blockers = self
            .reads
            .read_blockers(own, settings, key.issue().clone())
            .await
            .map_err(|error| failure(&error))?;
        let parent = self
            .reads
            .read_parent(own, settings, key.issue().clone())
            .await
            .map_err(|error| failure(&error))?;
        let mut parent_state = None;
        if let Some(parent) = &parent {
            let parent_key = ItemKey::new(key.project().clone(), own, parent.number.clone());
            if self
                .dag
                .item(&parent_key)
                .await
                .map_err(dag_failure)?
                .is_none()
            {
                parent_state = Some(
                    match self
                        .reads
                        .read_issue(own, settings, parent.number.clone())
                        .await
                    {
                        Ok(read) => issue_state(&read),
                        Err(error) if error.read_failure() == ReadFailureKind::NotFound => {
                            ItemState::Gone
                        }
                        Err(error) => return Err(failure(&error)),
                    },
                );
            }
        }
        Ok(Read::Full(Box::new(FullRead {
            issue,
            blockers,
            parent,
            parent_state,
        })))
    }

    /// The state of `key`, in a repository other than the project's own, from the blockers read
    /// of the lowest-keyed row in the project's repository that it blocks; `None` when no such
    /// row lists it.
    async fn read_foreign(
        &self,
        key: &ItemKey,
        own: &str,
        settings: &AdmissionSettings,
    ) -> Result<Read, AttemptFailure> {
        let Some(stored) = self.dag.item(key).await.map_err(dag_failure)? else {
            return Ok(Read::Foreign(None));
        };
        let Some(blocked) = stored
            .item
            .blocking
            .iter()
            .find(|blocked| blocked.repository() == own)
        else {
            return Ok(Read::Foreign(None));
        };
        let blockers = self
            .reads
            .read_blockers(own, settings, blocked.issue().clone())
            .await
            .map_err(|error| failure(&error))?;
        Ok(Read::Foreign(
            blockers
                .iter()
                .find(|dependency| dependency_key(key.project(), dependency) == *key)
                .map(|dependency| ItemState::from_open(dependency.open)),
        ))
    }

    /// The locked part of a run, in `tx`: the DAG write and the `replan` upserts. Gives how many
    /// `replan` jobs it coalesced.
    async fn write(
        &self,
        tx: &LockedTx,
        key: &ItemKey,
        own: &str,
        settings: &AdmissionSettings,
        read: Read,
    ) -> Result<usize, WriteError> {
        let mut items = PgTrackedItems::new(tx);
        let current = items.item(key).await?;
        let mut stub_states = BTreeMap::new();
        let mut foreign = Vec::new();
        let observed = match read {
            Read::Full(full) => {
                let parent_key = full
                    .parent
                    .as_ref()
                    .map(|parent| ItemKey::new(key.project().clone(), own, parent.number.clone()));
                let parent_row = match &parent_key {
                    Some(parent_key) => items.item(parent_key).await?,
                    None => None,
                };
                let provenance =
                    self.provenance(own, &full.issue, full.parent.as_ref(), parent_row.as_ref());
                let trusted = settings
                    .trust
                    .trusts_owner(&full.issue.labels, provenance.owner.as_ref());
                for dependency in &full.blockers {
                    let blocker = dependency_key(key.project(), dependency);
                    let state = ItemState::from_open(dependency.open);
                    if blocker.repository() != own {
                        foreign.push((blocker.clone(), state));
                    }
                    stub_states.insert(blocker, state);
                }
                if let (Some(parent_key), Some(state)) = (&parent_key, full.parent_state) {
                    stub_states.insert(parent_key.clone(), state);
                }
                let listed = u64::try_from(full.blockers.len()).unwrap_or(u64::MAX);
                let (issue_type, kind) = item_dag::node_type(&settings.kinds, &full.issue);
                let observed = Observed::Issue(ObservedIssue {
                    key: key.clone(),
                    state: issue_state(&full.issue),
                    issue_type,
                    kind,
                    labels: full.issue.labels.clone(),
                    provenance,
                    trusted,
                    unread_blockers: full.issue.blocked_by.saturating_sub(listed),
                    blockers: full.blockers,
                    parent: parent_key.clone(),
                    tracker: TrackerFields {
                        title: full.issue.title.clone(),
                        short_title: None,
                        msw_state: None,
                        assignees: full.issue.assignees.clone(),
                        updated_at: None,
                        closed_at: None,
                    },
                });
                Some(observed)
            }
            Read::Gone => Some(Observed::Stub {
                key: key.clone(),
                state: ItemState::Gone,
            }),
            Read::Foreign(state) => state.map(|state| Observed::Stub {
                key: key.clone(),
                state,
            }),
        };

        let mut targets = Targets::default();
        if let Some(observed) = observed {
            let has_queue_item = PgJobQueue::has_work_item_in(tx, key, own).await?;
            let change = diff(
                current.as_ref().map(|stored| &stored.item),
                &observed,
                has_queue_item,
            );
            if let Some(stored) = &current {
                let mark = mark(&stored.item.row, &change.row);
                let judged_with =
                    full_after(stored, &change.row).then(|| settings.commit.0.clone());
                let write = ItemWrite {
                    key: key.clone(),
                    row: change.row.clone(),
                    expected: Some(stored.version),
                    edges: change.edges.clone(),
                    stub_states,
                    bookkeeping: Bookkeeping {
                        judged_with,
                        inadmissible_since: mark,
                        msw_state_since: Mark::Keep,
                        waiting_since: Mark::Keep,
                    },
                };
                items.write(write).await?;
                targets.add(key, change.causes);
                let before = stored.item.row.state;
                let after = state_after(stored, &change.row);
                if before.counts_open() != after.counts_open() {
                    let pointing: BTreeSet<_> = stored
                        .item
                        .children
                        .union(&stored.item.blocking)
                        .cloned()
                        .collect();
                    for row in pointing {
                        if admitted(&mut items, &row).await? {
                            targets.add_one(&row, ReplanCause::BlockerStateChanged);
                        }
                    }
                }
                let parent_after = match (&change.row, &change.edges) {
                    (RowWrite::Demote { .. }, _) => None,
                    (_, Some(edges)) => parent_of(edges),
                    (_, None) => stored.item.parent.clone(),
                };
                if stored.item.parent != parent_after {
                    for parent in [stored.item.parent.as_ref(), parent_after.as_ref()]
                        .into_iter()
                        .flatten()
                    {
                        if admitted(&mut items, parent).await? {
                            targets.add_one(parent, ReplanCause::ChildrenChanged);
                        }
                    }
                }
            } else if change.row != RowWrite::Unchanged {
                let mut write = ItemWrite::new(key.clone(), change.row.clone(), None);
                write.edges = change.edges.clone();
                write.stub_states = stub_states;
                write.bookkeeping = Bookkeeping {
                    judged_with: Some(settings.commit.0.clone()),
                    inadmissible_since: Mark::Keep,
                    msw_state_since: Mark::Keep,
                    waiting_since: Mark::Keep,
                };
                items.write(write).await?;
                targets.add(key, change.causes);
                if let Some(parent) = change.edges.as_ref().and_then(parent_of)
                    && admitted(&mut items, &parent).await?
                {
                    targets.add_one(&parent, ReplanCause::ChildrenChanged);
                }
            }
        } else if let Some(stored) = &current {
            // A number in another repository that no row's read lists: stamp it only.
            let write = ItemWrite::new(key.clone(), RowWrite::Unchanged, Some(stored.version));
            items.write(write).await?;
        }

        for (stub, state) in foreign {
            let Some(stored) = items.item(&stub).await? else {
                continue;
            };
            if stored.item.row.depth != Depth::Stub || stored.item.row.state == state {
                continue;
            }
            let observed = Observed::Stub {
                key: stub.clone(),
                state,
            };
            let change = diff(Some(&stored.item), &observed, false);
            if change.row == RowWrite::Unchanged {
                continue;
            }
            items
                .write(ItemWrite::new(
                    stub.clone(),
                    change.row,
                    Some(stored.version),
                ))
                .await?;
            if stored.item.row.state.counts_open() != state.counts_open() {
                for row in &stored.item.blocking {
                    if admitted(&mut items, row).await? {
                        targets.add_one(row, ReplanCause::BlockerStateChanged);
                    }
                }
            }
        }

        let count = targets.0.len();
        for (target, causes) in targets.0 {
            PgJobQueue::coalesce_in(tx, replan_job(&target, &causes)).await?;
        }
        Ok(count)
    }

    /// The provenance of `issue`, read in the project's repository `own`, with its owner under
    /// D5: the person who filed it; for an issue the plane filed, the owner of its parent row
    /// when that row is full, and otherwise the owner the rule gives `parent`'s author; and none
    /// for any other bot.
    fn provenance(
        &self,
        own: &str,
        issue: &Issue,
        parent: Option<&ParentIssue>,
        parent_row: Option<&StoredItem>,
    ) -> ItemProvenance {
        let is_self = |login: &Login, bot: bool| {
            self.senders.class_of(own, &login.0, bot) == ActorClass::Self_
        };
        let author_is_self = is_self(&issue.author, issue.author_is_bot);
        let parent_owner = if !author_is_self {
            None
        } else if let Some(row) = parent_row.filter(|row| row.item.row.depth == Depth::Full) {
            row.item
                .row
                .provenance
                .as_ref()
                .and_then(|provenance| provenance.owner.clone())
        } else {
            parent.and_then(|parent| {
                let author = parent.author.as_ref()?;
                item_owner(
                    author,
                    parent.author_is_bot,
                    is_self(author, parent.author_is_bot),
                    None,
                )
            })
        };
        ItemProvenance {
            author: issue.author.clone(),
            author_is_bot: issue.author_is_bot,
            surface: if author_is_self {
                Surface::Plane
            } else {
                Surface::Tracker
            },
            owner: item_owner(
                &issue.author,
                issue.author_is_bot,
                author_is_self,
                parent_owner.as_ref(),
            ),
        }
    }
}

impl<R: ReconcileReads + 'static> PlaneJobHandler for Reconcile<R> {
    fn run(&self, job: Job) -> HandlerFuture {
        let handler = self.clone();
        Box::pin(async move { handler.reconcile(&job).await })
    }

    fn reopen_exhausted(&self) -> Option<Duration> {
        Some(PENDING_RETRY)
    }
}

/// A full read of an issue in the project's repository.
struct FullRead {
    issue: Issue,
    blockers: Vec<Dependency>,
    parent: Option<ParentIssue>,
    /// The parent's state, read when the DAG held no row for it.
    parent_state: Option<ItemState>,
}

/// What the reads outside the lock found.
enum Read {
    /// The issue, in the project's repository.
    Full(Box<FullRead>),
    /// The tracker does not find the issue.
    Gone,
    /// A number in another repository, with the state a pointing row's blockers read gives it.
    Foreign(Option<ItemState>),
}

/// The causes of each `replan` a run coalesces, by number.
#[derive(Default)]
struct Targets(BTreeMap<ItemKey, BTreeSet<ReplanCause>>);

impl Targets {
    fn add(&mut self, key: &ItemKey, causes: BTreeSet<ReplanCause>) {
        if !causes.is_empty() {
            self.0.entry(key.clone()).or_default().extend(causes);
        }
    }

    fn add_one(&mut self, key: &ItemKey, cause: ReplanCause) {
        self.0.entry(key.clone()).or_default().insert(cause);
    }
}

/// Why the locked part of a run failed.
#[derive(Debug, thiserror::Error)]
enum WriteError {
    #[error(transparent)]
    Dag(#[from] TrackedItemsError),
    #[error(transparent)]
    Queue(#[from] PgJobQueueError),
}

impl From<TxError> for WriteError {
    fn from(error: TxError) -> Self {
        Self::Queue(error.into())
    }
}

impl TxFailure for WriteError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Dag(error) => error.keeps_session(),
            Self::Queue(error) => error.keeps_session(),
        }
    }
}

/// The `replan` job of `target` for `causes`.
fn replan_job(target: &ItemKey, causes: &BTreeSet<ReplanCause>) -> NewJob {
    NewJob {
        scope: NewJobScope::Service(ServiceScope {
            project: target.project().clone(),
            issue: Some(target.issue().clone()),
        }),
        kind: Kind::Job(JobKind::Replan),
        executor: Executor::Plane,
        requirements: Value::Object(serde_json::Map::new()),
        payload: Value::Object(ReplanCause::payload(target, causes)),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: Some(item_dag::replan_key(target)),
    }
}

/// Whether the row of `key` is admitted, read under the lock.
async fn admitted(
    items: &mut PgTrackedItems<'_>,
    key: &ItemKey,
) -> Result<bool, TrackedItemsError> {
    Ok(items
        .item(key)
        .await?
        .is_some_and(|stored| stored.item.row.admitted))
}

/// How a write of `row` over the stored `before` sets `inadmissible_since`: now when an admitted
/// row stops being admissible, cleared while it is admissible, and kept otherwise.
fn mark(before: &item_dag::ItemRow, row: &RowWrite) -> Mark {
    let admissible = match row {
        RowWrite::Insert(after) | RowWrite::Update(after) => after.admissible,
        RowWrite::Unchanged => before.admissible,
        RowWrite::Demote { .. } => false,
    };
    if admissible {
        Mark::Clear
    } else if before.admitted && before.admissible {
        Mark::Now
    } else {
        Mark::Keep
    }
}

/// Whether the row is full after `row` is written over `stored`.
fn full_after(stored: &StoredItem, row: &RowWrite) -> bool {
    match row {
        RowWrite::Insert(after) | RowWrite::Update(after) => after.depth == Depth::Full,
        RowWrite::Unchanged => stored.item.row.depth == Depth::Full,
        RowWrite::Demote { .. } => false,
    }
}

/// The row's state after `row` is written over `stored`.
fn state_after(stored: &StoredItem, row: &RowWrite) -> ItemState {
    match row {
        RowWrite::Insert(after) | RowWrite::Update(after) => after.state,
        RowWrite::Unchanged => stored.item.row.state,
        RowWrite::Demote { state } => *state,
    }
}

/// The target of the `parent` edge among `edges`.
fn parent_of(edges: &BTreeSet<Edge>) -> Option<ItemKey> {
    edges
        .iter()
        .find(|edge| edge.kind == EdgeKind::Parent)
        .map(|edge| edge.to.clone())
}

/// The key of a dependency in `project`.
fn dependency_key(project: &ProjectId, dependency: &Dependency) -> ItemKey {
    ItemKey::new(
        project.clone(),
        dependency.repository.clone(),
        dependency.number.clone(),
    )
}

/// The state an issue read gives: open or closed.
fn issue_state(issue: &Issue) -> ItemState {
    ItemState::from_open(issue.state.eq_ignore_ascii_case("open"))
}

/// A tracker error as the attempt's failure: `ATTEMPT_OUTCOME_KIND_THROTTLED` with the host's
/// wait for a rate limit, and `ATTEMPT_OUTCOME_KIND_FAILED` otherwise.
fn failure(error: &impl ReadFailure) -> AttemptFailure {
    match error.read_failure() {
        ReadFailureKind::RateLimited { retry_after } => AttemptFailure {
            outcome: AttemptOutcomeKind::Throttled,
            retry_after,
            class: RetryClass::Retryable,
        },
        ReadFailureKind::NotFound | ReadFailureKind::Other => AttemptFailure::failed(),
    }
}

/// A lock-free DAG read's error as the attempt's failure.
fn dag_failure(_error: TrackedItemsError) -> AttemptFailure {
    AttemptFailure::failed()
}

#[cfg(test)]
mod tests {
    use mintswarm_domain::item_dag::{ItemRow, ItemState};

    use super::*;

    fn row(admissible: bool, admitted: bool) -> ItemRow {
        ItemRow {
            key: ItemKey::new(ProjectId("p".to_owned()), "o/r", IssueNumber(1)),
            depth: Depth::Full,
            state: ItemState::Open,
            issue_type: None,
            kind: None,
            labels: Vec::new(),
            provenance: None,
            unread_blockers: 0,
            admissible,
            admitted,
            tracker: None,
        }
    }

    #[test]
    fn the_mark_is_set_when_an_admitted_row_stops_being_admissible() {
        let before = row(true, true);
        assert_eq!(
            mark(&before, &RowWrite::Update(row(false, true))),
            Mark::Now
        );
        assert_eq!(
            mark(&before, &RowWrite::Update(row(true, true))),
            Mark::Clear
        );
        assert_eq!(mark(&row(false, true), &RowWrite::Unchanged), Mark::Keep);
        assert_eq!(
            mark(&row(true, false), &RowWrite::Update(row(false, false))),
            Mark::Keep
        );
    }

    #[test]
    fn a_rate_limit_fails_as_throttled_with_its_wait() {
        struct Limited;
        impl ReadFailure for Limited {
            fn read_failure(&self) -> ReadFailureKind {
                ReadFailureKind::RateLimited {
                    retry_after: Some(Duration::from_secs(120)),
                }
            }
        }
        let failed = failure(&Limited);
        assert_eq!(failed.outcome, AttemptOutcomeKind::Throttled);
        assert_eq!(failed.retry_after, Some(Duration::from_secs(120)));
    }
}
