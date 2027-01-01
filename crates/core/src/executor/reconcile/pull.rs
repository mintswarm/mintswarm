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
//!    pull request that is gone. A handler that writes facts ([`ReconcilePull::with_facts`])
//!    also reads, for a merged pull request whose body reverts another of the code repository
//!    ([`pull_facts::reverted_pr`]), that reverted pull request; one the tracker does not find or
//!    that is not merged is taken as none, and any other error fails the attempt as above.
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
//!    counts in its warning instead. The same transaction reads the full node row the reverted
//!    pull request's head branch names, and the fact item of that row and of the linked one: its
//!    kind and the components its labels name, none for a goal or an idea. After the commit, a
//!    handler with a writer builds the run's facts ([`super::pull_facts`]): `pr_opened` on the
//!    linked item at the pull request's `created_at`, and `pr_reverted` on the reverted pull
//!    request's item at this pull request's `merged_at`, with `revert_pr` this pull request.
//!    Each is built on every run and only on its own item, never on the job's number, the pull
//!    request's; a pull request with no item for a fact builds none. The locked transaction
//!    also reads the fact ids stored on those items, and a fact whose id is stored already is
//!    left out, so a rerun stores no second row whichever plane instance runs it. The rest are
//!    returned in the completion, appended in the queue's locked transaction.
//!
//! 4. **The reviews, after the write commits.** With the engine's [`ReviewedCalls`] and a row
//!    linked to an item, [`observed::observe`] ends the item's open `approve_pr` call for the
//!    pull request when its reviews decide it, through the engine writer in a locked transaction
//!    of its own, with the ending `observed`. Without an open call it reads nothing more;
//!    otherwise it reads the head of the pull request's base branch, the CODEOWNERS file at that
//!    commit, the changed files and each reviewer's role. The run's usage names what it did under `observed`: `none`, the outcome,
//!    or the writer's refusal. A failed read fails the attempt as in step 2, and a failed answer
//!    fails it, with the pull row committed, and carries the run's facts; the retry runs the job
//!    again, which ends the call once.
//! 5. **An unread team, last.** A run that left a team's job open because its members were not
//!    read logs a warning with the counts and the number of teams left unread, and fails as
//!    retryable, or throttled for a rate limit, after everything above is done, carrying the
//!    run's facts, which the failing's locked transaction appends. Until the team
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

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_domain::facts::ids::FactId;
use mintswarm_domain::facts::{Fact, Item};
use mintswarm_domain::hosting::{CodeOwnersFile, RepoReadError, RepoReads};
use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId, RevId};
use mintswarm_domain::item_dag::pull::{self, PullFacts, PullKey, PullRow, pull_diff};
use mintswarm_domain::item_dag::{Depth, ItemKey, ItemRow};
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
use mintswarm_proto::otlp::{self, Export};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Value, json};

use super::TrackerReads;
use super::observed::{self, ObserveError, Reviewed, ReviewedCalls};
use super::pull_facts::{self, PullFactWriter, reverted_pr};
use super::review_requests::{self, PullWriteError, RequestInputs};
use crate::executor::facts::node_item;
use crate::executor::{Done, HandlerFailure, HandlerFuture, PlaneJobHandler};
use crate::facts::{PgFacts, PgFactsError};
use crate::item_dag::postgres::PgTrackedItems;
use crate::item_dag::{Mark, PullWrite, TrackedItems, TrackedItemsError};
use crate::queue::{LimitedClient, PgJobQueue};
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
    /// What the run's facts are written with; unset, the run writes none.
    facts: Option<Arc<PullFactWriter>>,
}

impl<R> std::fmt::Debug for ReconcilePull<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReconcilePull")
            .field("queue", &self.queue)
            .field("repositories", &self.repositories)
            .field("facts", &self.facts)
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
            facts: self.facts.clone(),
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
        /// What its facts are built from.
        opened: Box<Opened>,
    },
    /// The tracker does not find the pull request.
    Gone,
}

/// What a pull request's facts are built from, as read.
#[derive(Clone)]
struct Opened {
    /// The login that opened it; `None` when the account was deleted.
    author: Option<Login>,
    /// When it was opened, as the host stamps it.
    created_at: String,
    /// When it was merged; `None` unless it was.
    merged_at: Option<String>,
    /// The merged pull request it reverts, for a merged revert pull request when the handler
    /// writes facts.
    reverted: Option<Reverted>,
}

/// The merged pull request a merged revert pull request undoes, as read outside the lock.
#[derive(Clone)]
struct Reverted {
    /// Its number.
    number: PrNumber,
    /// Its head branch, which names its item.
    branch: String,
    /// The login that opened it; `None` when the account was deleted.
    author: Option<Login>,
}

/// What the locked part of a run did, and the item the row is linked to after it.
struct WriteOutcome {
    /// `inserted`, `updated`, `unchanged`, `deleted` or `absent`.
    outcome: &'static str,
    /// The row's linked item; `None` for a deleted or absent row.
    item: Option<ItemKey>,
    /// The fact item of the node row the row links to; `None` when it links to none, or to a
    /// row that names no fact item.
    fact_item: Option<Item>,
    /// The fact item of the node row the reverted pull request's head branch names, when the
    /// pull request reverts one and that row is full.
    reverted_item: Option<Item>,
    /// The fact ids already stored on those items, read in the same transaction.
    recorded: HashSet<FactId>,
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
            facts: None,
        }
    }

    /// The handler that also returns the run's `pr_opened` and `pr_reverted`, written by
    /// `writer` ([`super::pull_facts`]).
    #[must_use]
    pub fn with_facts(mut self, writer: PullFactWriter) -> Self {
        self.facts = Some(Arc::new(writer));
        self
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
    ) -> Result<Done, HandlerFailure> {
        self.reconcile_pull_with(job, Some(calls)).await
    }

    /// Runs the `reconcile_pull` job `job`; see the module documentation.
    async fn reconcile_pull(&self, job: &Job) -> Result<Done, HandlerFailure> {
        self.reconcile_pull_with(job, self.calls.as_deref()).await
    }

    /// Runs the `reconcile_pull` job `job` with `calls` as the hook, if any.
    async fn reconcile_pull_with(
        &self,
        job: &Job,
        calls: Option<&dyn ReviewedCalls>,
    ) -> Result<Done, HandlerFailure> {
        let JobScope::Service(ServiceScope {
            project,
            issue: Some(number),
        }) = &job.scope
        else {
            return Err(AttemptFailure::failed().into());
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
            }
            .into());
        };
        let read = self.read(&key, &settings).await?;
        let (observed_reads, facts, reviews, opened) = match &read {
            Read::Facts {
                facts,
                base,
                head,
                reviews,
                opened,
            } => (
                Some((base.clone(), head.clone(), reviews.clone())),
                Some(facts.as_ref().clone()),
                reviews.clone(),
                Some(opened.as_ref().clone()),
            ),
            Read::Gone => (None, None, Vec::new(), None),
        };
        let reverted_branch = opened
            .as_ref()
            .and_then(|opened| opened.reverted.as_ref())
            .map(|reverted| reverted.branch.clone());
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
            let mut written = write(
                &mut PgTrackedItems::new(&tx),
                &key,
                own,
                &settings,
                read,
                reverted_branch.as_deref(),
            )
            .await?;
            if self.facts.is_some() {
                written.recorded = recorded(tx.client(), &written).await?;
            }
            let requests = review_requests::write_in(&tx, &key, inputs).await?;
            Ok::<_, PullWriteError>((written, requests))
        }
        .await;
        let (written, requests) = tx
            .finish(result)
            .await
            .map_err(|_| AttemptFailure::failed())?;
        let facts = self.run_facts(&key, &written, opened.as_ref());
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
                .map_err(|error| {
                    let failure = match error {
                        ObserveError::Read(error) => attempt_failure(&error),
                        ObserveError::Calls(error) => {
                            tracing::warn!(target: "reconcile_pull",
                                repository = key.repository(), number = key.number().0, %error,
                                "the observed review was not written");
                            AttemptFailure::failed()
                        }
                    };
                    HandlerFailure::with_facts(failure, facts.clone())
                })?;
            usage["observed"] = Value::String(observed);
        }
        if requests.unread > 0 {
            tracing::warn!(target: "reconcile_pull", repository = key.repository(),
                number = key.number().0, unread = requests.unread,
                review_requests = %requests.usage(),
                "a review request's team was not read; its job stays open");
            return Err(HandlerFailure::with_facts(
                teams.failed.unwrap_or_else(AttemptFailure::failed),
                facts,
            ));
        }
        Ok(Done {
            usage,
            facts,
            ..Done::default()
        })
    }

    /// The run's facts, when the handler has a writer: `pr_opened` of `key` on the item its row
    /// links to, and `pr_reverted` of the pull request it reverts on that pull request's item,
    /// each from what `opened` read and `written` found.
    fn run_facts(
        &self,
        key: &PullKey,
        written: &WriteOutcome,
        opened: Option<&Opened>,
    ) -> Vec<Export> {
        let (Some(writer), Some(opened)) = (self.facts.as_deref(), opened) else {
            return Vec::new();
        };
        let mut built = Vec::new();
        if let Some(item) = &written.fact_item {
            built.extend(pull_facts::pr_opened(
                writer,
                item.clone(),
                key.number(),
                opened.author.as_ref(),
                &opened.created_at,
            ));
        }
        if let (Some(item), Some(reverted)) = (&written.reverted_item, &opened.reverted) {
            built.extend(pull_facts::pr_reverted(
                writer,
                item.clone(),
                &reverted.number,
                reverted.author.as_ref(),
                key.number(),
                opened.merged_at.as_deref(),
            ));
        }
        built
            .into_iter()
            .filter(|export| {
                otlp::decode(export)
                    .ok()
                    .and_then(|fact| fact.fact_id())
                    .is_none_or(|id| !written.recorded.contains(&id))
            })
            .collect()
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
            .read_requested_reviewers(repository, settings, pr.clone())
            .await
        {
            Ok(requested) => requested,
            Err(error) => return gone_or(&error),
        };
        let facts = PullFacts::from_reads(&detail, &reviews, &requested)
            .ok_or_else(AttemptFailure::failed)?;
        let reverted = if self.facts.is_some() && detail.merged {
            match reverted_pr(&detail.body, repository) {
                Some(reverted) if reverted != pr => {
                    self.read_reverted(repository, settings, reverted).await?
                }
                _ => None,
            }
        } else {
            None
        };
        Ok(Read::Facts {
            facts: Box::new(facts),
            base: detail.base,
            head: detail.head,
            reviews,
            opened: Box::new(Opened {
                author: detail.author,
                created_at: detail.created_at,
                merged_at: detail.merged_at,
                reverted,
            }),
        })
    }

    /// The pull request `number` that a merged revert pull request names, outside any lock:
    /// `None` when the tracker does not find it or it is not merged. Any other error fails the
    /// attempt, as the other reads do.
    async fn read_reverted(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        number: PrNumber,
    ) -> Result<Option<Reverted>, AttemptFailure> {
        match self
            .reads
            .read_pull(repository, settings, number.clone())
            .await
        {
            Ok(detail) if detail.merged => Ok(Some(Reverted {
                number,
                branch: detail.branch.0,
                author: detail.author,
            })),
            Ok(_) => Ok(None),
            Err(error) => match error.read_failure() {
                ReadFailureKind::NotFound => Ok(None),
                _ => Err(attempt_failure(&error)),
            },
        }
    }
}

/// The locked part of a run, in `items`: the pull row's write or deletion. Gives what it did,
/// with the row's linked item, its fact item under `settings`, and the fact item of the node row
/// `reverted`, the reverted pull request's head branch, names.
async fn write(
    items: &mut PgTrackedItems<'_>,
    key: &PullKey,
    own: &str,
    settings: &AdmissionSettings,
    read: Read,
    reverted: Option<&str>,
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
                fact_item: None,
                reverted_item: None,
                recorded: HashSet::new(),
            });
        }
        Read::Facts { facts, .. } => *facts,
    };
    let mut item = None;
    let mut fact_item = None;
    if let Some(node) = full_node(items, key, own, &facts.head_branch).await? {
        fact_item = node_item(own, node.0.issue().clone(), &node.1, settings);
        item = Some(node.0);
    }
    let reverted_item = match reverted {
        Some(branch) => full_node(items, key, own, branch)
            .await?
            .and_then(|(node, row)| node_item(own, node.issue().clone(), &row, settings)),
        None => None,
    };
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
        fact_item,
        reverted_item,
        recorded: HashSet::new(),
    })
}

/// The fact ids stored on the items of `written`'s facts, read on `client`, the locked
/// transaction's connection: a fact whose id one of them holds is not returned again, whichever
/// plane instance stored it.
async fn recorded(
    client: &LimitedClient,
    written: &WriteOutcome,
) -> Result<HashSet<FactId>, TrackedItemsError> {
    let mut keys = Vec::new();
    for item in [&written.fact_item, &written.reverted_item]
        .into_iter()
        .flatten()
    {
        if !keys.contains(item.key()) {
            keys.push(item.key().clone());
        }
    }
    let mut recorded = HashSet::new();
    for key in &keys {
        let facts = PgFacts::item_in(client, key)
            .await
            .map_err(|error| match error {
                PgFactsError::Query(error) => TrackedItemsError::Postgres(error),
                PgFactsError::Unanswered(error) => TrackedItemsError::Unanswered(error),
                PgFactsError::Pool(error) => TrackedItemsError::Pool(error),
                other => TrackedItemsError::Invalid(other.to_string()),
            })?;
        recorded.extend(facts.iter().filter_map(Fact::fact_id));
    }
    Ok(recorded)
}

/// The full node row in `own` of the item the head branch `branch` names, in `key`'s project,
/// with its key; `None` when the branch names no item or its row is missing or a stub.
async fn full_node(
    items: &mut PgTrackedItems<'_>,
    key: &PullKey,
    own: &str,
    branch: &str,
) -> Result<Option<(ItemKey, ItemRow)>, TrackedItemsError> {
    let Some(number) = pull::item_of_branch(branch).map(IssueNumber) else {
        return Ok(None);
    };
    let node = ItemKey::new(key.project().clone(), own, number);
    Ok(items
        .item(&node)
        .await?
        .map(|stored| stored.item.row)
        .filter(|row| row.depth == Depth::Full)
        .map(|row| (node, row)))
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

    /// `None`: the job's number is a pull request's, so a failed `reconcile_pull` writes no
    /// executor facts on it.
    fn fact_issue(&self, _job: &Job) -> Option<IssueNumber> {
        None
    }
}
