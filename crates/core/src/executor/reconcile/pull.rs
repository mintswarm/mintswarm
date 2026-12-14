//! The `reconcile_pull` handler: re-reads one pull request into the work-item DAG's pull rows
//! (design §7.3 of #578).
//!
//! A `reconcile_pull` job is a per-pull-request project service job, keyed
//! `reconcile_pull:<project>:<repository>#<number>` ([`pull::reconcile_pull_key`]): its scope's
//! `issue` is the pull request's number, and its payload names the code repository
//! ([`pull::reconcile_pull_payload`]). A run:
//!
//! 1. **Settings.** Takes the project's loaded [`AdmissionSettings`], as `reconcile` does: until
//!    they load it fails as transient, waiting at least [`TRANSIENT_RETRY_MIN`].
//! 2. **Reads, outside any lock.** The pull request, its reviews and its requested reviewers. A
//!    pull request the tracker does not find is deleted below. A rate limit fails the attempt as
//!    `ATTEMPT_OUTCOME_KIND_THROTTLED`, with the host's wait; any other error, or facts the
//!    rules cannot read, fail it.
//! 3. **Write, under the lock.** One `LockedTx` of the job queue: it reads the stored pull row
//!    and the node row of the head branch's item in the project's tracker repository, links the
//!    row when that node row is full, applies [`pull_diff`] and writes the row by version, or
//!    deletes it. A write that raised the row's version, or inserted it, appends one
//!    `plane.pull_changed` naming the row's linked item to the watch log in the same
//!    transaction, taking the watch log's lock after the queue's; a write that only stamped the
//!    row, a deletion and an absent row append nothing.
//!
//! It plans no job. A job that runs out of retries is re-opened [`PENDING_RETRY`] later.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId};
use mintswarm_domain::item_dag::pull::{self, PullFacts, PullKey, PullRow, pull_diff};
use mintswarm_domain::item_dag::{Depth, ItemKey};
use mintswarm_domain::queue::RetryClass;
use mintswarm_domain::tracker::{PullDetail, RequestedReviewers, Review, Reviews};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AttemptFailure, Job, JobScope, NewJob, NewJobScope, ServiceScope,
};
use mintswarm_proto::job::v1::{Executor, JobKind};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Value, json};

use super::{TrackerReads, failure};
use crate::executor::{Done, HandlerFuture, PlaneJobHandler};
use crate::item_dag::postgres::PgTrackedItems;
use crate::item_dag::{Mark, PullWrite, TrackedItems, TrackedItemsError};
use crate::queue::PgJobQueue;
use crate::state_sync::queue::PENDING_RETRY;
use crate::tracker::{ReadFailure, ReadFailureKind};
use crate::watch::item_events::Changes;
use crate::watch::{AdmissionLookup, AdmissionSettings, ProjectAdmission, TRANSIENT_RETRY_MIN};

/// The tracker reads a `reconcile_pull` run makes, for the code repository it names, with the
/// project's loaded admission settings.
pub trait PullReads: Send + Sync {
    /// The reads' error, which tells a missing pull request and a rate limit apart.
    type Error: ReadFailure + std::error::Error + Send + Sync + 'static;

    /// The pull request's own fields.
    fn read_pull(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        pr: PrNumber,
    ) -> impl Future<Output = Result<PullDetail, Self::Error>> + Send;

    /// Every review of the pull request, in the host's order.
    fn read_reviews(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        pr: PrNumber,
    ) -> impl Future<Output = Result<Vec<Review>, Self::Error>> + Send;

    /// The people and teams a review is requested from, with the people that are bots.
    fn read_requested_reviewers(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        pr: PrNumber,
    ) -> impl Future<Output = Result<RequestedReviewers, Self::Error>> + Send;
}

impl<T> PullReads for TrackerReads<T>
where
    T: Reviews,
    T::Error: ReadFailure,
{
    type Error = T::Error;

    async fn read_pull(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        pr: PrNumber,
    ) -> Result<PullDetail, T::Error> {
        self.tracker.read_pull(pr).await
    }

    async fn read_reviews(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        pr: PrNumber,
    ) -> Result<Vec<Review>, T::Error> {
        self.tracker.read_reviews(pr).await
    }

    async fn read_requested_reviewers(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        pr: PrNumber,
    ) -> Result<RequestedReviewers, T::Error> {
        self.tracker.read_requested_reviewers(pr).await
    }
}

/// The handler of `reconcile_pull`.
pub struct ReconcilePull<R> {
    queue: PgJobQueue,
    reads: Arc<R>,
    admission: ProjectAdmission,
    repositories: Arc<HashMap<ProjectId, String>>,
}

impl<R> std::fmt::Debug for ReconcilePull<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReconcilePull")
            .field("queue", &self.queue)
            .field("repositories", &self.repositories)
            .finish_non_exhaustive()
    }
}

impl<R> Clone for ReconcilePull<R> {
    fn clone(&self) -> Self {
        Self {
            queue: self.queue.clone(),
            reads: Arc::clone(&self.reads),
            admission: self.admission.clone(),
            repositories: Arc::clone(&self.repositories),
        }
    }
}

/// What the reads outside the lock found.
enum Read {
    /// The pull request's facts.
    Facts(Box<PullFacts>),
    /// The tracker does not find the pull request.
    Gone,
}

impl<R: PullReads + 'static> ReconcilePull<R> {
    /// The handler that writes the DAG's pull rows through `queue`'s locked transactions,
    /// reading the tracker through `reads`. `admission` gives each project's loaded settings,
    /// and `repositories` names the repository whose issues each project tracks (`owner/name`,
    /// in any case), whose full rows pull rows link to.
    pub fn new(
        queue: PgJobQueue,
        reads: Arc<R>,
        admission: ProjectAdmission,
        repositories: HashMap<ProjectId, String>,
    ) -> Self {
        let repositories = repositories
            .into_iter()
            .map(|(project, repository)| (project, repository.to_ascii_lowercase()))
            .collect();
        Self {
            queue,
            reads,
            admission,
            repositories: Arc::new(repositories),
        }
    }

    /// Runs the `reconcile_pull` job `job`; see the module documentation.
    async fn reconcile_pull(&self, job: &Job) -> Result<Done, AttemptFailure> {
        let JobScope::Service(ServiceScope {
            project,
            issue: Some(number),
        }) = &job.scope
        else {
            return Err(AttemptFailure::failed());
        };
        let key = pull::reconcile_pull_target(project, number, &job.payload)
            .ok_or_else(AttemptFailure::failed)?;
        let own = self
            .repositories
            .get(project)
            .ok_or_else(AttemptFailure::failed)?;
        let AdmissionLookup::Loaded(settings) = self.admission.get(project) else {
            return Err(AttemptFailure {
                outcome: AttemptOutcomeKind::Failed,
                retry_after: Some(TRANSIENT_RETRY_MIN),
                class: RetryClass::Retryable,
            });
        };
        let read = self.read(&key, &settings).await?;
        let tx = self
            .queue
            .begin_locked()
            .await
            .map_err(|_| AttemptFailure::failed())?;
        let result = write(&mut PgTrackedItems::new(&tx), &key, own, read).await;
        let outcome = tx
            .finish(result)
            .await
            .map_err(|_| AttemptFailure::failed())?;
        Ok(Done {
            usage: json!({ "pull": outcome }),
            ..Done::default()
        })
    }

    /// The tracker reads of `key`, outside any lock.
    async fn read(
        &self,
        key: &PullKey,
        settings: &AdmissionSettings,
    ) -> Result<Read, AttemptFailure> {
        let repository = key.repository();
        let pr = key.number().clone();
        let gone_or = |error: &R::Error| match error.read_failure() {
            ReadFailureKind::NotFound => Ok(Read::Gone),
            _ => Err(failure(error)),
        };
        let detail = match self.reads.read_pull(repository, settings, pr.clone()).await {
            Ok(detail) => detail,
            Err(error) => return gone_or(&error),
        };
        let reviews = match self
            .reads
            .read_reviews(repository, settings, pr.clone())
            .await
        {
            Ok(reviews) => reviews,
            Err(error) => return gone_or(&error),
        };
        let requested = match self
            .reads
            .read_requested_reviewers(repository, settings, pr)
            .await
        {
            Ok(requested) => requested,
            Err(error) => return gone_or(&error),
        };
        let facts = PullFacts::from_reads(&detail, &reviews, &requested)
            .ok_or_else(AttemptFailure::failed)?;
        Ok(Read::Facts(Box::new(facts)))
    }
}

/// The locked part of a run, in `items`: the pull row's write or deletion. Gives what it did:
/// `inserted`, `updated`, `unchanged`, `deleted` or `absent`.
async fn write(
    items: &mut PgTrackedItems<'_>,
    key: &PullKey,
    own: &str,
    read: Read,
) -> Result<&'static str, TrackedItemsError> {
    let stored = items.pull(key).await?;
    let facts = match read {
        Read::Gone => {
            return Ok(if items.delete_pull(key).await? {
                "deleted"
            } else {
                "absent"
            });
        }
        Read::Facts(facts) => *facts,
    };
    let head_item = pull::item_of_branch(&facts.head_branch).map(IssueNumber);
    let mut item = None;
    if let Some(head_item) = head_item {
        let node = ItemKey::new(key.project().clone(), own, head_item);
        if items
            .item(&node)
            .await?
            .is_some_and(|stored| stored.item.row.depth == Depth::Full)
        {
            item = Some(node);
        }
    }
    let row = PullRow::new(key.clone(), facts, item);
    let change = pull_diff(
        stored.as_ref().map(|stored| &stored.row),
        stored
            .as_ref()
            .is_some_and(|stored| stored.ready_at.is_some()),
        row,
    );
    let outcome = match &change.row {
        pull::PullRowWrite::Insert(_) => "inserted",
        pull::PullRowWrite::Update(_) => "updated",
        pull::PullRowWrite::Unchanged => "unchanged",
    };
    let linked = match &change.row {
        pull::PullRowWrite::Insert(row) | pull::PullRowWrite::Update(row) => row.item.clone(),
        pull::PullRowWrite::Unchanged => stored.as_ref().and_then(|stored| stored.row.item.clone()),
    };
    let expected = stored.map(|stored| stored.version);
    let mark = |now: bool| if now { Mark::Now } else { Mark::Keep };
    let version = items
        .write_pull(PullWrite {
            key: key.clone(),
            row: change.row,
            expected,
            phase_since: mark(change.phase_since),
            ready_at: mark(change.ready_at),
        })
        .await?;
    let mut changes = Changes::default();
    changes.pull_written(key, expected, version, linked.as_ref());
    items
        .append_events(changes.events(), SystemTime::now())
        .await?;
    Ok(outcome)
}

/// The `reconcile_pull` job of `key` at `priority`: a plane service job of `key`'s project and
/// number, keyed by [`pull::reconcile_pull_key`], whose payload names the repository
/// ([`pull::reconcile_pull_payload`]), ready at once.
pub fn reconcile_pull_job(key: &PullKey, priority: i32) -> NewJob {
    NewJob {
        scope: NewJobScope::Service(ServiceScope {
            project: key.project().clone(),
            issue: Some(IssueNumber(key.number().0)),
        }),
        kind: Kind::Job(JobKind::ReconcilePull),
        executor: Executor::Plane,
        requirements: Value::Object(serde_json::Map::new()),
        payload: Value::Object(pull::reconcile_pull_payload(key)),
        priority,
        delay: Duration::ZERO,
        coalesce_key: Some(pull::reconcile_pull_key(key)),
    }
}

impl<R: PullReads + 'static> PlaneJobHandler for ReconcilePull<R> {
    fn run(&self, job: Job) -> HandlerFuture {
        let handler = self.clone();
        Box::pin(async move { handler.reconcile_pull(&job).await })
    }

    fn reopen_exhausted(&self) -> Option<Duration> {
        Some(PENDING_RETRY)
    }
}
