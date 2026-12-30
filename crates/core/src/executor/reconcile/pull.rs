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
//!    rules cannot read, fail it. Then the pull request's open review request jobs, and the
//!    members of each team whose job ends (`review_requests.rs`); a members read that fails, a
//!    team the tracker does not find included, leaves that team unread and is never taken for a
//!    pull request that is gone.
//! 3. **Write, under the lock.** One `LockedTx` of the job queue: it reads the stored pull row
//!    and the node row of the head branch's item in the project's tracker repository, links the
//!    row when that node row is full, applies [`pull_diff`] and writes the row by version, or
//!    deletes it. A write that raised the row's version, or inserted it, appends one
//!    `plane.pull_changed` naming the row's linked item to the watch log in the same
//!    transaction, taking the watch log's lock after the queue's; a write that only stamped the
//!    row, a deletion and an absent row append nothing. In the same transaction it opens the pull
//!    request's review request jobs and ends those whose request the tracker no longer lists, or
//!    all of them for a pull request that is closed, merged, a draft or gone
//!    (`review_requests.rs`). A failure of either rolls both back and fails the attempt. A team
//!    job that would end without its members read stays open with no outcome, and the rest is
//!    written. The run's usage counts the review requests `opened`, `observed` and `withdrawn`
//!    under `review_requests`; a run that left a team unread fails (step 5), so it reports those
//!    counts in its warning instead.
//!
//! 4. **The reviews, after the write commits.** With the engine's [`ReviewedCalls`] and a row
//!    linked to an item, [`observed::observe`] ends the item's open `approve_pr` call for the
//!    pull request when its reviews decide it, through the engine writer in a locked transaction
//!    of its own, with the ending `observed`. Without an open call it reads nothing more;
//!    otherwise it reads the head of the pull request's base branch, the CODEOWNERS file at that
//!    commit, the changed files and each reviewer's role. The run's usage names what it did under `observed`: `none`, the outcome,
//!    or the writer's refusal. A failed read fails the attempt as in step 2, and a failed answer
//!    fails it, with the pull row committed; the retry runs the job again, which ends the call
//!    once.
//! 5. **An unread team, last.** A run that left a team's job open because its members were not
//!    read logs a warning with the counts and the number of teams left unread, and fails as
//!    retryable, or throttled for a rate limit, after everything above is done. Until the team
//!    reads again, or the pull request closes, merges or becomes a draft, every run fails so:
//!    later deliveries for the pull request merge into the failed `reconcile_pull` job and run on
//!    its retry schedule, re-opened [`PENDING_RETRY`] later once its retries run out, though each
//!    run still writes the pull row and the other review requests.
//!
//! The handler plans no `replan` and no job of the run: it opens and ends the pull request's
//! review request jobs in the locked write, while the answer's step still plans the run's next
//! jobs. A job that runs
//! out of retries is re-opened [`PENDING_RETRY`] later. Until #1253 wires the engine writer in,
//! [`ReconcilePull::new`] leaves the hook unset and step 4 does not run.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_domain::hosting::{CodeOwnersFile, RepoReadError, RepoReads};
use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId, RevId};
use mintswarm_domain::item_dag::pull::{self, PullFacts, PullKey, PullRow, pull_diff};
use mintswarm_domain::item_dag::{Depth, ItemKey};
use mintswarm_domain::queue::RetryClass;
use mintswarm_domain::tracker::{
    ChangedFile, CodeOwners, Collaborators, Login, PullDetail, RepoRole, RequestedReviewers,
    Review, Reviews, Teams,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AttemptFailure, Job, JobScope, NewJob, NewJobScope, ServiceScope,
};
use mintswarm_proto::job::v1::{Executor, JobKind};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Value, json};

use super::TrackerReads;
use super::observed::{self, ObserveError, Reviewed, ReviewedCalls};
use super::review_requests::{self, PullWriteError, RequestInputs};
use crate::executor::{Done, HandlerFailure, HandlerFuture, PlaneJobHandler};
use crate::item_dag::postgres::PgTrackedItems;
use crate::item_dag::{Mark, PullWrite, TrackedItems, TrackedItemsError};
use crate::queue::PgJobQueue;
use crate::state_sync::queue::PENDING_RETRY;
use crate::tracker::{ReadFailure, ReadFailureKind, attempt_failure};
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

    /// The commit at the head of `branch`, as [`RepoReads::branch_head`] reads it.
    fn read_branch_head(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        branch: BranchName,
    ) -> impl Future<Output = Result<RevId, Self::Error>> + Send;

    /// The CODEOWNERS file in force at the full commit id `rev`, as
    /// [`CodeOwners::read_codeowners`] reads it.
    fn read_codeowners(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        rev: RevId,
    ) -> impl Future<Output = Result<Option<CodeOwnersFile>, Self::Error>> + Send;

    /// Every file the pull request changes.
    fn read_changed_files(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        pr: PrNumber,
    ) -> impl Future<Output = Result<Vec<ChangedFile>, Self::Error>> + Send;

    /// `login`'s role on the repository, as [`Collaborators::read_permission`] reads it.
    fn read_permission(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        login: Login,
    ) -> impl Future<Output = Result<RepoRole, Self::Error>> + Send;

    /// Every member of the repository owner's team `slug`, bots included, as
    /// [`Teams::read_team_members`] reads it.
    fn read_team_members(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        slug: &str,
    ) -> impl Future<Output = Result<Vec<Login>, Self::Error>> + Send;
}

impl<T> PullReads for TrackerReads<T>
where
    T: Reviews + CodeOwners + Collaborators + RepoReads + Teams,
    T::Error: ReadFailure + From<RepoReadError>,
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

    async fn read_branch_head(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        branch: BranchName,
    ) -> Result<RevId, T::Error> {
        Ok(self.tracker.branch_head(&branch).await?)
    }

    async fn read_codeowners(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        rev: RevId,
    ) -> Result<Option<CodeOwnersFile>, T::Error> {
        self.tracker.read_codeowners(rev).await
    }

    async fn read_changed_files(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        pr: PrNumber,
    ) -> Result<Vec<ChangedFile>, T::Error> {
        self.tracker.read_changed_files(pr).await
    }

    async fn read_permission(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        login: Login,
    ) -> Result<RepoRole, T::Error> {
        self.tracker.read_permission(login).await
    }

    async fn read_team_members(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        slug: &str,
    ) -> Result<Vec<Login>, T::Error> {
        self.tracker.read_team_members(slug).await
    }
}

/// The handler of `reconcile_pull`.
pub struct ReconcilePull<R> {
    queue: PgJobQueue,
    reads: Arc<R>,
    admission: ProjectAdmission,
    repositories: Arc<HashMap<ProjectId, String>>,
    /// The engine's open `approve_pr` calls, which the reviews may end; unset until #1253.
    calls: Option<Arc<dyn ReviewedCalls>>,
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
            calls: self.calls.clone(),
        }
    }
}

/// What the reads outside the lock found.
enum Read {
    /// The pull request's facts, with its base branch, its head and its reviews as read.
    Facts {
        /// The facts the row is written from.
        facts: Box<PullFacts>,
        /// The pull request's base branch.
        base: BranchName,
        /// The pull request's head.
        head: RevId,
        /// Its reviews, in host order.
        reviews: Vec<Review>,
    },
    /// The tracker does not find the pull request.
    Gone,
}

/// What the locked part of a run did, and the item the row is linked to after it.
struct WriteOutcome {
    /// `inserted`, `updated`, `unchanged`, `deleted` or `absent`.
    outcome: &'static str,
    /// The row's linked item; `None` for a deleted or absent row.
    item: Option<ItemKey>,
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
            calls: None,
        }
    }

    /// Runs the `reconcile_pull` job `job` with `calls` as the hook in place of the handler's
    /// own: the tests' engine writer, until #1253 gives the handler one.
    #[cfg_attr(
        not(all(test, feature = "pg-tests")),
        expect(dead_code, reason = "only the tests call the writer until #1253 lands")
    )]
    pub(crate) async fn run_observing(
        &self,
        job: &Job,
        calls: &dyn ReviewedCalls,
    ) -> Result<Done, AttemptFailure> {
        self.reconcile_pull_with(job, Some(calls)).await
    }

    /// Runs the `reconcile_pull` job `job`; see the module documentation.
    async fn reconcile_pull(&self, job: &Job) -> Result<Done, AttemptFailure> {
        self.reconcile_pull_with(job, self.calls.as_deref()).await
    }

    /// Runs the `reconcile_pull` job `job` with `calls` as the hook, if any.
    async fn reconcile_pull_with(
        &self,
        job: &Job,
        calls: Option<&dyn ReviewedCalls>,
    ) -> Result<Done, AttemptFailure> {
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
        let (observed_reads, facts, reviews) = match &read {
            Read::Facts {
                facts,
                base,
                head,
                reviews,
            } => (
                Some((base.clone(), head.clone(), reviews.clone())),
                Some(facts.as_ref().clone()),
                reviews.clone(),
            ),
            Read::Gone => (None, None, Vec::new()),
        };
        let teams = review_requests::read(
            &self.queue,
            self.reads.as_ref(),
            &settings,
            &key,
            facts.as_ref(),
        )
        .await?;
        let inputs = RequestInputs {
            facts,
            reviews,
            members: teams.members,
        };
        let tx = self
            .queue
            .begin_locked()
            .await
            .map_err(|_| AttemptFailure::failed())?;
        let result = async {
            let written = write(&mut PgTrackedItems::new(&tx), &key, own, read).await?;
            let requests = review_requests::write_in(&tx, &key, inputs).await?;
            Ok::<_, PullWriteError>((written, requests))
        }
        .await;
        let (written, requests) = tx
            .finish(result)
            .await
            .map_err(|_| AttemptFailure::failed())?;
        let mut usage = json!({ "pull": written.outcome, "review_requests": requests.usage() });
        if let (Some(calls), Some(item), Some((base, head, reviews))) =
            (calls, &written.item, &observed_reads)
        {
            let reviewed = Reviewed {
                key: &key,
                item,
                base,
                head,
                reviews,
            };
            let observed = observed::observe(calls, self.reads.as_ref(), &settings, reviewed)
                .await
                .map_err(|error| match error {
                    ObserveError::Read(error) => attempt_failure(&error),
                    ObserveError::Calls(error) => {
                        tracing::warn!(target: "reconcile_pull", repository = key.repository(),
                            number = key.number().0, %error, "the observed review was not written");
                        AttemptFailure::failed()
                    }
                })?;
            usage["observed"] = Value::String(observed);
        }
        if requests.unread > 0 {
            tracing::warn!(target: "reconcile_pull", repository = key.repository(),
                number = key.number().0, unread = requests.unread,
                review_requests = %requests.usage(),
                "a review request's team was not read; its job stays open");
            return Err(teams.failed.unwrap_or_else(AttemptFailure::failed));
        }
        Ok(Done {
            usage,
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
            _ => Err(attempt_failure(error)),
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
        Ok(Read::Facts {
            facts: Box::new(facts),
            base: detail.base,
            head: detail.head,
            reviews,
        })
    }
}

/// The locked part of a run, in `items`: the pull row's write or deletion. Gives what it did,
/// with the row's linked item.
async fn write(
    items: &mut PgTrackedItems<'_>,
    key: &PullKey,
    own: &str,
    read: Read,
) -> Result<WriteOutcome, TrackedItemsError> {
    let stored = items.pull(key).await?;
    let facts = match read {
        Read::Gone => {
            let outcome = if items.delete_pull(key).await? {
                "deleted"
            } else {
                "absent"
            };
            return Ok(WriteOutcome {
                outcome,
                item: None,
            });
        }
        Read::Facts { facts, .. } => *facts,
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
    Ok(WriteOutcome {
        outcome,
        item: linked,
    })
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
        Box::pin(async move {
            handler
                .reconcile_pull(&job)
                .await
                .map_err(HandlerFailure::from)
        })
    }

    fn reopen_exhausted(&self) -> Option<Duration> {
        Some(PENDING_RETRY)
    }

    /// `None`: the job's number is a pull request's, so a failed `reconcile_pull` writes no
    /// executor facts on it.
    fn fact_issue(&self, _job: &Job) -> Option<IssueNumber> {
        None
    }
}
