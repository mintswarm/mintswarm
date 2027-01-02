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
//!    without its comments, then who set the trusted labels it carries and, when the intake
//!    trust lists no authors, their permissions on the tracker through the
//!    [`TrustRule`](crate::trust_permissions::TrustRule), its blockers and its
//!    parent, and the parent's state when the DAG has no row for it. An issue the tracker does not find is `gone`. When a
//!    `tracker.state` or `tracker.short_title` role is in field mode and the row is predicted
//!    full, by the same judge the write uses over the lock-free rows, the field-mode roles are
//!    read by name in one read; a field-class finding keeps the values the row holds, and is
//!    logged. For a number in another repository, which the project's tracker cannot read, the
//!    state comes from the blockers read of the lowest-keyed row it blocks. A rate limit fails the attempt as
//!    `ATTEMPT_OUTCOME_KIND_THROTTLED`, with the host's wait; any other error fails it.
//! 3. **Write, under the lock.** One `LockedTx` of the job queue: it re-reads the row and its
//!    parent, resolves the owner (D5), judges whether the row is full, applies
//!    [`diff`], writes the row with its tracker fields, its edges and stubs and its bookkeeping,
//!    refreshes the stubs in other repositories the blockers read shows changed, and coalesces
//!    one `replan` per number the change concerns. A full row whose field-mode roles were not
//!    read before the lock, because the prediction said otherwise, fails the attempt, which is
//!    retried. After the DAG writes and before the `replan` upserts it appends one
//!    `plane.item_changed` per item row whose version rose or that was inserted, stubs
//!    included, and one `plane.pull_changed` per pull row the write linked or unlinked, to the
//!    watch log in the same transaction, taking the watch log's lock after the queue's. The DAG
//!    write, the events, the `replan` upserts and `NOTIFY msw_jobs` commit together, and an
//!    error rolls all of them back (D7). A deleted row and a row only stamped get no event.
//!
//! The tracker fields plan no `replan`: a change in them alone raises the row's version only.
//! `msw_state_since` and `waiting_since` are stamped by the rules of `tracker_marks`.
//!
//! A full row the write inserts or promotes links the pull rows whose head branch names it,
//! and a demotion clears those links: the DAG store does both inside the row write. The pull
//! rows themselves are written by the `reconcile_pull` handler in [`pull`].
//!
//! Built [`Reconcile::with_sources`], a full row's write also records the source items its body
//! names ([`sources::named_sources`]) with [`TrackedItems::add_sources`], after the row write
//! and before the events, so the pairs commit or roll back with the row. Pairs are only added:
//! a later body that names no source leaves them, and stubs, gone and foreign reads record
//! none.
//!
//! In the same write, after the pairs, a full row whose body holds a source reference that
//! [`mode_for`] the issue surface forbids also coalesces one body rewrite job
//! ([`body_rewrite_job`]) with the body [`sources::rewritten_body`] gives and the digest of the
//! body read, so the pairs always commit before the body loses its reference, and a refused
//! coalesce rolls the row, the pairs and the events back. A rewritten body longer than
//! [`ISSUE_BODY_LIMIT`] characters is not planned, and is logged. Stubs, gone and foreign reads,
//! and a handler built without sources plan none.
//!
//! A run that finds nothing changed only stamps the row's `reconciled_at` and enqueues no
//! `replan`. Built [`Reconcile::with_priority_reads`], every run for a number in the project's
//! repository, closes included, also marks it on the project's `priority_read` job in the same
//! locked transaction, which costs no write when the waiting job holds the mark already.
//! A job that runs out of retries is re-opened [`PENDING_RETRY`] later, since no escalation can
//! be raised for it.

pub mod github;
pub(crate) mod observed;
#[cfg(test)]
mod observed_test;
pub mod pull;
pub mod pull_facts;
#[cfg(test)]
mod pull_facts_test;
mod review_requests;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_config::Eligibility;
use mintswarm_domain::field::{FieldError, FieldFinding, FieldRead, FieldSource, read_labels};
use mintswarm_domain::ids::{IssueNumber, ProjectId};
use mintswarm_domain::item_dag::{
    self, Depth, Edge, EdgeKind, ItemKey, ItemProvenance, ItemState, NodeKind, Observed,
    ObservedIssue, ReplanCause, RowWrite, Surface, TrackedItem, TrackerFields, diff,
};
use mintswarm_domain::queue::RetryClass;
use mintswarm_domain::source_ref::{self, RepoLocator, mode_for};
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::{
    Collaborators, Dependency, Direction, Issue, Issues, LabelHistory, LabelSetters, Links, Login,
    ParentIssue, RepoRole,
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

use super::{Done, HandlerFailure, HandlerFuture, PlaneJobHandler, priority_read};
use crate::item_dag::postgres::PgTrackedItems;
use crate::item_dag::sources::{self, ProjectSources, SourceItem};
use crate::item_dag::{
    Bookkeeping, ItemDag, ItemWrite, Mark, PgItemDag, StoredItem, TrackedItems, TrackedItemsError,
};
use crate::queue::{
    ISSUE_BODY_LIMIT, LockedTx, PgJobQueue, PgJobQueueError, TxError, TxFailure, body_digest,
    body_rewrite_job,
};
use crate::state_sync::queue::PENDING_RETRY;
use crate::tracker::{ReadFailure, ReadFailureKind, attempt_failure};
use crate::watch::item_events::Changes;
use crate::watch::{
    AdmissionLookup, AdmissionSettings, ItemKinds, ProjectAdmission, ProjectSenders, SenderClasses,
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

    /// Who set each of `labels`, which the issue carries.
    fn read_label_setters(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        issue: IssueNumber,
        labels: &[String],
    ) -> impl Future<Output = Result<LabelSetters, Self::Error>> + Send;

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
    T: Issues + LabelHistory + Links + Collaborators + NamedFieldReads,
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

    async fn read_label_setters(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        issue: IssueNumber,
        labels: &[String],
    ) -> Result<LabelSetters, T::Error> {
        self.tracker.read_label_setters(issue, labels).await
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
    sources: Arc<HashMap<ProjectId, ProjectSources>>,
    priority_reads: bool,
}

impl<R> std::fmt::Debug for Reconcile<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reconcile")
            .field("queue", &self.queue)
            .field("dag", &self.dag)
            .field("repositories", &self.repositories)
            .field("priority_reads", &self.priority_reads)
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
            sources: Arc::clone(&self.sources),
            priority_reads: self.priority_reads,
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
            sources: Arc::new(HashMap::new()),
            priority_reads: false,
        }
    }

    /// The handler that also records, in the write of each full row, the source items its body
    /// names among each project's `sources` ([`sources::named_sources`]). Without it a run
    /// records none.
    pub fn with_sources(mut self, sources: HashMap<ProjectId, ProjectSources>) -> Self {
        self.sources = Arc::new(sources);
        self
    }

    /// The source items `issue`'s body names, as an item of the project's repository `own`.
    fn named(&self, project: &ProjectId, own: &str, issue: &Issue) -> BTreeSet<SourceItem> {
        let Some(project_sources) = self.sources.get(project) else {
            return BTreeSet::new();
        };
        let Ok(landing) = RepoLocator::parse(own) else {
            return BTreeSet::new();
        };
        sources::named_sources(&issue.body, &landing, project_sources)
    }

    /// The body rewrite job `issue`'s body calls for, as an item of the project's repository
    /// `own`: `None` when the body needs no rewrite, or when the rewritten body is longer than
    /// [`ISSUE_BODY_LIMIT`] characters, which is logged.
    fn rewrite(&self, project: &ProjectId, own: &str, issue: &Issue) -> Option<NewJob> {
        let project_sources = self.sources.get(project)?;
        let landing = RepoLocator::parse(own).ok()?;
        let body = sources::rewritten_body(
            &issue.body,
            &landing,
            project_sources,
            mode_for(source_ref::Surface::IssueText),
        )?;
        let length = body.chars().count();
        if length > ISSUE_BODY_LIMIT {
            tracing::warn!(target: "reconcile", project = %project.0, issue = issue.number.0,
                length, "the rewritten body is past the tracker's limit, so it is not written");
            return None;
        }
        Some(body_rewrite_job(
            project,
            &issue.number,
            body_digest(&issue.body),
            body,
        ))
    }

    /// The handler that also marks each number of the project's repository it reconciles,
    /// closes included, on the project's `priority_read` job in its locked transaction
    /// ([`priority_read::mark_issue_in`]), so the issue's priority is read at once. Only for a
    /// plane that runs `priority_read` jobs.
    pub fn with_priority_reads(mut self) -> Self {
        self.priority_reads = true;
        self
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
            Err(error) => return Err(attempt_failure(&error)),
        };
        let rule = settings.rule(self.senders.roles(own));
        let carried = rule.carried(&issue.labels);
        let setters = if carried.is_empty() {
            LabelSetters::default()
        } else {
            self.reads
                .read_label_setters(own, settings, key.issue().clone(), &carried)
                .await
                .map_err(|error| attempt_failure(&error))?
        };
        let judgement = rule.judge_now(&issue.labels, &setters).await;
        let trusted = judgement.eligibility == Eligibility::Trusted;
        let admitted_by = judgement.admitted_by;
        let blockers = self
            .reads
            .read_blockers(own, settings, key.issue().clone())
            .await
            .map_err(|error| attempt_failure(&error))?;
        let parent = self
            .reads
            .read_parent(own, settings, key.issue().clone())
            .await
            .map_err(|error| attempt_failure(&error))?;
        let parent_row = match &parent {
            Some(parent) => {
                let parent_key = ItemKey::new(key.project().clone(), own, parent.number.clone());
                self.dag.item(&parent_key).await.map_err(dag_failure)?
            }
            None => None,
        };
        let mut parent_state = None;
        if let (Some(parent), None) = (&parent, &parent_row) {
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
                    Err(error) => return Err(attempt_failure(&error)),
                },
            );
        }
        let names = field_names(settings);
        let mut fields = None;
        if !names.is_empty() {
            let current = self.dag.item(key).await.map_err(dag_failure)?;
            let predicted = judge(
                &self.senders,
                own,
                &issue,
                trusted,
                || {
                    parent_owner(
                        &self.senders,
                        own,
                        parent.as_ref(),
                        parent_row.as_ref().map(|stored| &stored.item),
                    )
                },
                current.as_ref().map(|stored| &stored.item),
            );
            if predicted.full {
                let read = self
                    .reads
                    .read_named_fields(own, settings, key.issue().clone(), &names)
                    .await;
                let outcome = match read {
                    Ok(values) => FieldValues::Read(values),
                    Err(error) => field_outcome(&error)?,
                };
                if let FieldValues::Kept(finding) = outcome {
                    tracing::warn!(target: "reconcile", repository = own, issue = key.issue().0,
                        finding = finding.as_str(),
                        "the field read found drift, so the row keeps its stored field values");
                }
                fields = Some(outcome);
            }
        }
        Ok(Read::Full(Box::new(FullRead {
            issue,
            trusted,
            admitted_by,
            blockers,
            parent,
            parent_state,
            fields,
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
            .map_err(|error| attempt_failure(&error))?;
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
        let admitted_by = match &read {
            Read::Full(full) => full.admitted_by,
            Read::Gone | Read::Foreign(_) => None,
        };
        let mut named = BTreeSet::new();
        let mut rewrite = None;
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
                let current = current.as_ref().map(|stored| &stored.item);
                let judged = judge(
                    &self.senders,
                    own,
                    &full.issue,
                    full.trusted,
                    || {
                        parent_owner(
                            &self.senders,
                            own,
                            full.parent.as_ref(),
                            parent_row.as_ref().map(|stored| &stored.item),
                        )
                    },
                    current,
                );
                check_fields(
                    judged.full,
                    !field_names(settings).is_empty(),
                    full.fields.as_ref(),
                )?;
                if judged.full {
                    named = self.named(key.project(), own, &full.issue);
                    rewrite = self.rewrite(key.project(), own, &full.issue);
                }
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
                Some(Observed::Issue(observe(
                    key,
                    settings,
                    &full.issue,
                    full.blockers,
                    parent_key,
                    full.fields.as_ref(),
                    judged,
                    current,
                )))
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
        let mut changes = Changes::default();
        if let Some(observed) = observed {
            let has_queue_item = PgJobQueue::has_work_item_in(tx, key, own).await?;
            let change = diff(
                current.as_ref().map(|stored| &stored.item),
                &observed,
                has_queue_item,
            );
            let (msw_state_since, waiting_since) =
                tracker_marks(current.as_ref().map(|stored| &stored.item.row), &change.row)
                    .unwrap_or_default();
            if let Some(stored) = &current {
                let mark = mark(&stored.item.row, &change.row);
                let full = full_after(stored, &change.row);
                let judged_with = full.then(|| settings.settings_commit.0.clone());
                let admitted_permission = full.then_some(admitted_by).flatten();
                let write = ItemWrite {
                    key: key.clone(),
                    row: change.row.clone(),
                    expected: Some(stored.version),
                    edges: change.edges.clone(),
                    stub_states,
                    bookkeeping: Bookkeeping {
                        judged_with,
                        admitted_permission,
                        inadmissible_since: mark,
                        msw_state_since,
                        waiting_since,
                    },
                };
                let written = items.write(write).await?;
                if !named.is_empty() {
                    items.add_sources(key, &named).await?;
                }
                if let Some(job) = rewrite.take() {
                    PgJobQueue::coalesce_in(tx, job).await?;
                }
                changes.item_written(key, Some(stored.version), &written);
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
                    judged_with: Some(settings.settings_commit.0.clone()),
                    admitted_permission: admitted_by,
                    inadmissible_since: Mark::Keep,
                    msw_state_since,
                    waiting_since,
                };
                let written = items.write(write).await?;
                if !named.is_empty() {
                    items.add_sources(key, &named).await?;
                }
                if let Some(job) = rewrite.take() {
                    PgJobQueue::coalesce_in(tx, job).await?;
                }
                changes.item_written(key, None, &written);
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
            let written = items.write(write).await?;
            changes.item_written(key, Some(stored.version), &written);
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
            let written = items
                .write(ItemWrite::new(
                    stub.clone(),
                    change.row,
                    Some(stored.version),
                ))
                .await?;
            changes.item_written(&stub, Some(stored.version), &written);
            if stored.item.row.state.counts_open() != state.counts_open() {
                for row in &stored.item.blocking {
                    if admitted(&mut items, row).await? {
                        targets.add_one(row, ReplanCause::BlockerStateChanged);
                    }
                }
            }
        }

        // In the same transaction, so the events commit or roll back with the writes they
        // report, and before the `replan` upserts, so a refused upsert rolls them back too.
        items
            .append_events(changes.events(), SystemTime::now())
            .await?;

        let count = targets.0.len();
        for (target, causes) in targets.0 {
            PgJobQueue::coalesce_in(tx, replan_job(&target, &causes)).await?;
        }
        if self.priority_reads && key.repository() == own {
            priority_read::mark_issue_in(tx, key.project(), key.issue()).await?;
        }
        Ok(count)
    }
}

impl<R: ReconcileReads + 'static> PlaneJobHandler for Reconcile<R> {
    fn run(&self, job: Job) -> HandlerFuture {
        let handler = self.clone();
        Box::pin(async move { handler.reconcile(&job).await.map_err(HandlerFailure::from) })
    }

    fn reopen_exhausted(&self) -> Option<Duration> {
        Some(PENDING_RETRY)
    }
}

/// A full read of an issue in the project's repository.
struct FullRead {
    issue: Issue,
    /// Whether it passes intake trust, by who set its trusted labels.
    trusted: bool,
    /// The role of the setter that made it eligible by the trust permission, if one did.
    admitted_by: Option<RepoRole>,
    blockers: Vec<Dependency>,
    parent: Option<ParentIssue>,
    /// The parent's state, read when the DAG held no row for it.
    parent_state: Option<ItemState>,
    /// The field-mode roles' read: `None` when they were not read.
    fields: Option<FieldValues>,
}

/// What a read of the field-mode roles gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FieldValues {
    /// The values, one per [`field_names`] entry, each `None` when unset.
    Read(Vec<Option<String>>),
    /// A field-class finding: the read counts as made, and the row keeps the values it holds.
    /// A 403 refusal and a deleted field give the same finding, so neither overwrites them.
    Kept(FieldFinding),
}

/// What [`judge`] decides of a full read.
#[derive(Debug)]
pub(crate) struct Judged {
    pub(crate) provenance: ItemProvenance,
    pub(crate) trusted: bool,
    /// Whether the read makes a full row ([`item_dag::makes_full_row`]).
    pub(crate) full: bool,
}

/// Whether the project `own` routes to classes `login` as one of the plane's own.
pub(crate) fn is_self(senders: &ProjectSenders, own: &str, login: &Login, bot: bool) -> bool {
    senders.class_of(own, &login.0, bot) == ActorClass::Self_
}

/// The one judge of a full read of `issue`, in the project's repository `own`, whose row is
/// `current` and which intake trust answered `trusted`: the provenance and whether the read
/// makes a full row. The owner
/// follows D5: the person who filed the issue; for an issue the plane filed, the one
/// `parent_owner` gives; and none for any other bot.
pub(crate) fn judge(
    senders: &ProjectSenders,
    own: &str,
    issue: &Issue,
    trusted: bool,
    parent_owner: impl FnOnce() -> Option<Login>,
    current: Option<&TrackedItem>,
) -> Judged {
    let author_is_self = is_self(senders, own, &issue.author, issue.author_is_bot);
    let parent_owner = if author_is_self { parent_owner() } else { None };
    let provenance = ItemProvenance {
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
    };
    Judged {
        provenance,
        trusted,
        full: item_dag::makes_full_row(trusted, current),
    }
}

/// The owner an issue the plane filed takes from its parent under D5: the owner of the parent's
/// row when that row is full, and otherwise the one the rule gives `parent`'s author.
pub(crate) fn parent_owner(
    senders: &ProjectSenders,
    own: &str,
    parent: Option<&ParentIssue>,
    parent_row: Option<&TrackedItem>,
) -> Option<Login> {
    if let Some(item) = parent_row.filter(|item| item.row.depth == Depth::Full) {
        return item
            .row
            .provenance
            .as_ref()
            .and_then(|provenance| provenance.owner.clone());
    }
    let parent = parent?;
    let author = parent.author.as_ref()?;
    item_owner(
        author,
        parent.author_is_bot,
        is_self(senders, own, author, parent.author_is_bot),
        None,
    )
}

/// The issue type name and work kind of `issue`, the item `key`: under [`ItemKinds::Shared`] by
/// the settings' one `kinds`, and under [`ItemKinds::ByTracker`] by the kinds of the mapping of
/// the tracking tracker its repository is, its kind read again by them, with no kind when no
/// tracking tracker is.
fn item_type(
    key: &ItemKey,
    settings: &AdmissionSettings,
    issue: &Issue,
) -> (Option<String>, Option<NodeKind>) {
    if settings.item_kinds == ItemKinds::Shared {
        return item_dag::node_type(&settings.kinds, issue);
    }
    let Some(kinds) = settings.kinds_of(key.repository()) else {
        return (issue.type_name.clone(), None);
    };
    let classified = Issue {
        issue_type: kinds.resolve(issue.type_name.as_deref(), &issue.labels),
        ..issue.clone()
    };
    item_dag::node_type(kinds, &classified)
}

/// The observed issue [`diff`] compares with the row `current`: `issue` as `judged`, with the
/// `blockers` read of it, its `parent` and the field-mode roles' values `fields`.
#[expect(
    clippy::too_many_arguments,
    reason = "each is one read of the issue, or what the reads are judged with"
)]
pub(crate) fn observe(
    key: &ItemKey,
    settings: &AdmissionSettings,
    issue: &Issue,
    blockers: Vec<Dependency>,
    parent: Option<ItemKey>,
    fields: Option<&FieldValues>,
    judged: Judged,
    current: Option<&TrackedItem>,
) -> ObservedIssue {
    let listed = u64::try_from(blockers.len()).unwrap_or(u64::MAX);
    let (issue_type, kind) = item_type(key, settings, issue);
    ObservedIssue {
        key: key.clone(),
        state: issue_state(issue),
        issue_type,
        kind,
        labels: issue.labels.clone(),
        provenance: judged.provenance,
        trusted: judged.trusted,
        unread_blockers: issue.blocked_by.saturating_sub(listed),
        blockers,
        parent,
        tracker: tracker_fields(
            settings,
            issue,
            fields,
            current.and_then(|item| item.row.tracker.as_ref()),
        ),
    }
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
    /// The row is full under the lock, but its field-mode roles were not read before it.
    #[error("the field-mode roles of a full row were not read before the lock")]
    FieldsUnread,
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
            Self::FieldsUnread => true,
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

/// The sources of the roles a full row keeps: `tracker.state` and `tracker.short_title`, in
/// that order, each `None` when its block is absent.
fn roles(settings: &AdmissionSettings) -> [Option<&FieldSource>; 2] {
    [
        settings.state.as_ref().map(|state| &state.source),
        settings.short_title.as_ref(),
    ]
}

/// The field names of the roles in field mode, in [`roles`] order.
pub(crate) fn field_names(settings: &AdmissionSettings) -> Vec<String> {
    roles(settings)
        .into_iter()
        .flatten()
        .filter_map(|source| match source {
            FieldSource::Field { name } => Some(name.clone()),
            FieldSource::Labels { .. } => None,
        })
        .collect()
}

/// The values of `msw-state` and the short title, in that order: a labels-mode role from the
/// issue's labels (a conflict reading as unset), and a field-mode role from `fields`, one entry
/// per [`field_names`] entry, or after a field-class finding from `stored`, the row's tracker
/// fields (NULL when it has none); `None` when the role is absent or unread.
fn role_values(
    settings: &AdmissionSettings,
    issue: &Issue,
    fields: Option<&FieldValues>,
    stored: Option<&TrackerFields>,
) -> [Option<String>; 2] {
    let labels: Vec<&str> = issue.labels.iter().map(String::as_str).collect();
    let stored_values = [
        stored.and_then(|fields| fields.msw_state.clone()),
        stored.and_then(|fields| fields.short_title.clone()),
    ];
    let mut field_index = 0;
    let mut role_index = 0;
    roles(settings).map(|role| {
        let kept = stored_values[role_index].clone();
        role_index += 1;
        match role {
            None => None,
            Some(FieldSource::Labels { label }) => match read_labels(label, &labels) {
                FieldRead::Value(value) => Some(value.name),
                FieldRead::Unset | FieldRead::Conflict(_) => None,
            },
            Some(FieldSource::Field { .. }) => {
                let value = match fields {
                    Some(FieldValues::Read(values)) => values.get(field_index).cloned().flatten(),
                    Some(FieldValues::Kept(_)) => kept,
                    None => None,
                };
                field_index += 1;
                value
            }
        }
    })
}

/// The tracker fields of a full read of `issue`, with the roles' values from [`role_values`]
/// over `fields` and the row's `stored` tracker fields.
fn tracker_fields(
    settings: &AdmissionSettings,
    issue: &Issue,
    fields: Option<&FieldValues>,
    stored: Option<&TrackerFields>,
) -> TrackerFields {
    let [msw_state, short_title] = role_values(settings, issue, fields, stored);
    TrackerFields {
        title: issue.title.clone(),
        short_title,
        msw_state,
        assignees: issue.assignees.clone(),
        updated_at: issue.updated_at.as_deref().and_then(utc_time),
        closed_at: issue.closed_at.as_deref().and_then(utc_time),
    }
}

/// An RFC 3339 `YYYY-MM-DDTHH:MM:SSZ` time as a [`SystemTime`]; `None` in any other form.
pub(crate) fn utc_time(text: &str) -> Option<SystemTime> {
    parse_utc_seconds(text).map(|seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
}

/// What a failed read of the field-mode roles gives: a field-class finding keeps the row's
/// stored values ([`FieldValues::Kept`]), and the read counts as made; anything else fails the
/// attempt through [`attempt_failure`], so a rate limit whose retries ran out fails it as
/// `ATTEMPT_OUTCOME_KIND_THROTTLED` with its wait.
fn field_outcome(error: &FieldError) -> Result<FieldValues, AttemptFailure> {
    match error {
        FieldError::Field(finding) => Ok(FieldValues::Kept(*finding)),
        FieldError::Exhausted(_) | FieldError::Transport(_) | FieldError::Refused(_) => {
            Err(attempt_failure(error))
        }
    }
}

/// Refuses a full row (`full`) with a field-mode role (`field_mode`) whose roles were not read
/// before the lock (`fields` is `None`); values read as unset, or kept after a finding, never
/// refuse it.
fn check_fields(
    full: bool,
    field_mode: bool,
    fields: Option<&FieldValues>,
) -> Result<(), WriteError> {
    if full && field_mode && fields.is_none() {
        Err(WriteError::FieldsUnread)
    } else {
        Ok(())
    }
}

/// The `msw_state_since` and `waiting_since` marks of a write of `row` over `before` (`None`
/// for a new row); `None` for an `Unchanged` write, which writes no marks. For each stamp, the
/// first rule that holds decides:
///
/// 1. A written row without tracker fields (a stub, or a demotion) clears both;
///    `waiting_since` is cleared too when no person is assigned.
/// 2. A row that had no tracker fields before (a new row, a promoted stub, or a full row from
///    before the tracker fields) is stamped now; so is a changed value: `msw-state` for
///    `msw_state_since`, and whether a person is assigned for `waiting_since`.
/// 3. Otherwise the stamp is kept.
fn tracker_marks(before: Option<&item_dag::ItemRow>, row: &RowWrite) -> Option<(Mark, Mark)> {
    let after = match row {
        RowWrite::Unchanged => return None,
        RowWrite::Insert(after) | RowWrite::Update(after) => after.tracker.as_ref(),
        RowWrite::Demote { .. } => None,
    };
    let Some(after) = after else {
        return Some((Mark::Clear, Mark::Clear));
    };
    let before = before.and_then(|row| row.tracker.as_ref());
    let msw_state_since = match before {
        Some(before) if before.msw_state == after.msw_state => Mark::Keep,
        _ => Mark::Now,
    };
    let waiting_since = if !after.person_assigned() {
        Mark::Clear
    } else if before.is_some_and(TrackerFields::person_assigned) {
        Mark::Keep
    } else {
        Mark::Now
    };
    Some((msw_state_since, waiting_since))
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
pub(crate) fn dependency_key(project: &ProjectId, dependency: &Dependency) -> ItemKey {
    ItemKey::new(
        project.clone(),
        dependency.repository.clone(),
        dependency.number.clone(),
    )
}

/// The state an issue read gives: open or closed.
pub(crate) fn issue_state(issue: &Issue) -> ItemState {
    ItemState::from_open(issue.state.eq_ignore_ascii_case("open"))
}

/// A lock-free DAG read's error as the attempt's failure.
fn dag_failure(_error: TrackedItemsError) -> AttemptFailure {
    AttemptFailure::failed()
}

#[cfg(test)]
mod tests {
    use mintswarm_domain::item_dag::{ItemRow, ItemState};
    use mintswarm_domain::retry::{Exhausted, Failure};
    use mintswarm_domain::tracker::Assignee;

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

            fn may_clear(&self) -> bool {
                true
            }
        }
        let failed = attempt_failure(&Limited);
        assert_eq!(failed.outcome, AttemptOutcomeKind::Throttled);
        assert_eq!(failed.retry_after, Some(Duration::from_secs(120)));
    }

    fn assignee(login: &str, bot: bool) -> Assignee {
        Assignee {
            login: Login(login.to_owned()),
            bot,
        }
    }

    /// A full row with tracker fields: `msw-state` `state` and `assignees`.
    fn tracked(state: Option<&str>, assignees: Vec<Assignee>) -> ItemRow {
        ItemRow {
            tracker: Some(TrackerFields {
                title: "Title".to_owned(),
                short_title: None,
                msw_state: state.map(str::to_owned),
                assignees,
                updated_at: None,
                closed_at: None,
            }),
            ..row(true, false)
        }
    }

    fn person() -> Vec<Assignee> {
        vec![assignee("zmij", false)]
    }

    fn stub_row() -> ItemRow {
        ItemRow {
            depth: Depth::Stub,
            ..row(false, false)
        }
    }

    #[test]
    fn tracker_marks_follow_the_rules_in_order() {
        use Mark::{Clear, Keep, Now};
        let before = tracked(Some("queued"), person());
        let retitled = ItemRow {
            tracker: before.tracker.clone().map(|fields| TrackerFields {
                title: "Retitled".to_owned(),
                ..fields
            }),
            ..before.clone()
        };
        /// A case: what it is, the stored row, the write, and the marks expected.
        type Case<'a> = (&'a str, Option<&'a ItemRow>, RowWrite, Option<(Mark, Mark)>);
        let cases: [Case<'_>; 10] = [
            (
                "a stub write",
                None,
                RowWrite::Insert(stub_row()),
                Some((Clear, Clear)),
            ),
            (
                "a demotion",
                Some(&before),
                RowWrite::Demote {
                    state: ItemState::Open,
                },
                Some((Clear, Clear)),
            ),
            (
                "a new full row with a person",
                None,
                RowWrite::Insert(tracked(None, person())),
                Some((Now, Now)),
            ),
            (
                "a new full row with only a bot",
                None,
                RowWrite::Insert(tracked(Some("queued"), vec![assignee("bee[bot]", true)])),
                Some((Now, Clear)),
            ),
            (
                "a full row from before the tracker fields",
                Some(&row(true, false)),
                RowWrite::Update(tracked(Some("queued"), person())),
                Some((Now, Now)),
            ),
            (
                "a changed msw-state",
                Some(&before),
                RowWrite::Update(tracked(Some("planning"), person())),
                Some((Now, Keep)),
            ),
            (
                "a title-only change",
                Some(&before),
                RowWrite::Update(retitled.clone()),
                Some((Keep, Keep)),
            ),
            (
                "a second person added",
                Some(&before),
                RowWrite::Update(tracked(
                    Some("queued"),
                    vec![assignee("alice", false), assignee("zmij", false)],
                )),
                Some((Keep, Keep)),
            ),
            (
                "the last person removed",
                Some(&before),
                RowWrite::Update(tracked(Some("queued"), vec![assignee("bee[bot]", true)])),
                Some((Keep, Clear)),
            ),
            (
                "an unchanged write",
                Some(&before),
                RowWrite::Unchanged,
                None,
            ),
        ];
        for (what, before, write, expected) in cases {
            assert_eq!(tracker_marks(before, &write), expected, "{what}");
        }
    }

    #[test]
    fn a_field_finding_keeps_the_stored_values_and_other_field_errors_fail() {
        assert_eq!(
            field_outcome(&FieldError::Field(FieldFinding::FieldMissing)),
            Ok(FieldValues::Kept(FieldFinding::FieldMissing))
        );
        let limited = FieldError::Exhausted(Exhausted {
            endpoint: "GET /repos/o/r/issues/1/issue-field-values".to_owned(),
            attempts: 3,
            last: Failure::RateLimited {
                wait: Some(Duration::from_secs(90)),
            },
        });
        let failed = field_outcome(&limited).expect_err("a rate limit fails");
        assert_eq!(failed.outcome, AttemptOutcomeKind::Throttled);
        assert_eq!(failed.retry_after, Some(Duration::from_secs(90)));
        assert_eq!(failed.class, RetryClass::Retryable);
        let timed_out = FieldError::Exhausted(Exhausted {
            endpoint: "GET /repos/o/r/issues/1/issue-field-values".to_owned(),
            attempts: 3,
            last: Failure::Timeout,
        });
        for error in [timed_out, FieldError::Transport("refused".to_owned())] {
            let failed = field_outcome(&error).expect_err("the attempt fails");
            assert_eq!(failed.outcome, AttemptOutcomeKind::Failed, "{error:?}");
        }
    }

    #[test]
    fn only_a_full_row_with_unread_field_roles_is_refused() {
        assert!(matches!(
            check_fields(true, true, None),
            Err(WriteError::FieldsUnread)
        ));
        assert!(check_fields(true, true, Some(&FieldValues::Read(vec![None, None]))).is_ok());
        assert!(
            check_fields(
                true,
                true,
                Some(&FieldValues::Kept(FieldFinding::FieldMissing))
            )
            .is_ok()
        );
        assert!(check_fields(false, true, None).is_ok());
        assert!(check_fields(true, false, None).is_ok());
    }

    #[test]
    fn unread_fields_keep_the_session_for_a_rollback() {
        assert!(WriteError::FieldsUnread.keeps_session());
    }
}
