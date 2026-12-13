//! The sweep, design §10 of #831 and B8 of #578: a project's periodic reconciliation pass, the
//! work-item DAG's first fill and its backstop for deliveries that never arrived, or were lost in
//! a watch-log gap. It never writes to a closed issue itself, so a close whose delivery is lost
//! is not written, and the issue keeps its `msw-state` value and status.
//!
//! A sweep is a `sweep` job per project, under [`sweep_key`], planned by [`plan_sweep`] when the
//! project's settings load and whenever a delivery may not have reached the hand-off, and
//! repeating every [`SWEEP_INTERVAL`]. A plan during a sweep sets the job's `rerun`, so any number
//! of them give exactly one follow-up. Every job the [`SweepHandler`] plans is at
//! [`SWEEP_PRIORITY`], below every other plane job, and a triggered planner that merges into one
//! raises it. One run plans:
//!
//! - **The trusted listing.** It lists the tracker repository's trusted issues through a
//!   [`Listing`] in the order [`queries`] gives: every one, open or closed, without a
//!   checkpoint, and the open ones plus every one updated since with one. Each listed number
//!   gets the pair, its `reconcile` and the `evaluate` it blocks, with [`Entry::swept`]: the
//!   state-sync cause [`Cause::Sweep`](crate::state_sync::rule::Cause::Sweep) and the approvals
//!   cause, so a command posted while the plane was down is judged. A project that does not
//!   evaluate, one without `tracker.state`, gets the `reconcile` alone. When the project
//!   evaluates, the sweep then lists the open pull requests and plans the `evaluate` of every
//!   one with the PR cause ([`Entry::pull`]), so the keeper evaluates it: it merges a pipeline
//!   pull request that is ready, and its skipped poster marks one into the work branch that no
//!   pipeline lands, a delivery lost while the plane was down included.
//! - **The active set.** It reads [`ItemDag::active_set`], the rows admitted or admissible and
//!   the stubs blocking an admitted open row, whatever the listings gave. A full row of the
//!   tracker repository the listing did not pair gets the pair, and every other one a
//!   `reconcile`.
//! - **The pull listing.** For each of the project's code repositories it lists the open pull
//!   requests, from at most [`MAX_PAGES`] pages, and the closed ones, most recently updated
//!   first, from at most [`CLOSED_PULL_PAGES`] pages, through a [`PullListing`]; a closed one
//!   updated before the checkpoint is left out. It compares them with [`ItemDag::pull_stamps`]
//!   and plans the `reconcile_pull` of each one with no row, with no stored `updated_at`, or
//!   listed as updated later than its row. It then deletes, under the lock, each unlinked pull
//!   row closed more than [`CLOSED_WINDOW_SECS`] before the first listing's `Date`, GitHub's
//!   clock, of a repository whose two listings both answered or that is no longer one of the
//!   project's code repositories, unless the run planned its `reconcile_pull`.
//!
//! When the checkpoint read, every listing and DAG read, and the deletion succeeded, the
//! project's settings had loaded for a project with code repositories, no job it planned was held by a cancelled or refused job, and
//! a listing gave a `Date`, the run is clean: it inserts one `sweep_commit` job carrying the
//! first listing's `Date`, blocked by a `pipeline` edge on each distinct `evaluate`,
//! `reconcile` and `reconcile_pull` job it planned, with live-only ends, so one already finished
//! blocks nothing. The [`SweepCommitHandler`] runs it once every one of them has finished, and
//! stores the `Date` as the project's checkpoint through a [`CheckpointStore`]. A job that keeps
//! failing keeps blocking its sweep's commit. Each sweep that plans a commit deletes the previous
//! one, which the sweep's payload names: the new sweep lists the old one's issues and every open
//! one, so the old commit is superseded.
//!
//! Every handler fails the attempt for a project it does not serve, and its exhausted jobs are
//! re-opened [`PENDING_RETRY`] later. Each reads its projects from a [`Served`] table, which
//! [`SweepHandler::shared`] and [`SweepCommitHandler::shared`] take from a caller that fills it
//! as projects load.

use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_config::{Trust, TrustMatch};
use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId};
use mintswarm_domain::item_dag::ItemKey;
use mintswarm_domain::item_dag::pull::PullKey;
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::Login;
use mintswarm_github::{IssueQuery, IssueState, MAX_PAGES, PullState, PullSummary};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AttemptFailure, Carry, Coalesced, EdgeEnd, Job, JobQueue, JobScope, NewEdge, NewJob,
    NewJobScope, ServiceScope, Successors,
};
use mintswarm_proto::job::v1::{BlockReason, Executor, JobKind};
use serde_json::{Map, Value, json};

use super::trigger::reconcile_job;
use super::{ItemDag, LockedItems, PullStamp, TrackedItems};
use crate::executor::reconcile::pull::reconcile_pull_job;
use crate::executor::{Done, HandlerFuture, PlaneJobHandler};
use crate::queue::{PgJobQueue, PgJobQueueError};
use crate::state_sync::Served;
use crate::state_sync::queue::{Entry, PENDING_RETRY, SWEEP_PRIORITY, plan_evaluate, plan_pair};
use crate::state_sync::store::CheckpointStore;
use crate::tracker::Listing;
use crate::watch::{AdmissionLookup, AdmissionSettings, ProjectAdmission};

/// How long after a sweep its project is swept again.
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(3600);

/// The payload key of a `sweep` job's last commit, and of a `sweep_commit` job's checkpoint.
const COMMIT: &str = "commit";
const SINCE: &str = "since";

/// The coalesce key of `project`'s one `sweep` job: `sweep:<project>`.
pub fn sweep_key(project: &ProjectId) -> String {
    format!("sweep:{}", project.0)
}

/// Coalesces `project`'s `sweep` job, ready at once: when the project's settings load and when a
/// delivery may not have reached the hand-off. A sweep already running runs once more after it.
pub async fn plan_sweep(
    queue: &PgJobQueue,
    project: &ProjectId,
) -> Result<Coalesced, PgJobQueueError> {
    queue
        .coalesce(NewJob {
            scope: NewJobScope::Service(ServiceScope {
                project: project.clone(),
                issue: None,
            }),
            kind: Kind::Job(JobKind::Sweep),
            executor: Executor::Plane,
            requirements: Value::Object(Map::new()),
            payload: Value::Object(Map::new()),
            priority: 0,
            delay: Duration::ZERO,
            coalesce_key: Some(sweep_key(project)),
        })
        .await
}

/// The payload of a `sweep_commit` job that stores `since`: `{"since": since}`.
pub fn commit_payload(since: &str) -> Value {
    json!({ "since": since })
}

/// The checkpoint a `sweep_commit` job's payload carries.
pub fn commit_since(payload: &Value) -> Option<&str> {
    payload.get(SINCE).and_then(Value::as_str)
}

/// The last commit a `sweep` job's payload names: `{"commit": "<job id>"}`.
pub fn last_commit(payload: &Value) -> Option<JobId> {
    payload
        .get(COMMIT)
        .and_then(Value::as_str)
        .map(|id| JobId(id.to_owned()))
}

/// The listings of one sweep under `trust`, in order, with the checkpoint `since`.
///
/// Each trusted label is one listing, and under `match: any` so is each trusted author, after
/// the labels; under `match: all` there are labels only, and the evaluation's trust check
/// filters the authors. With a checkpoint, the `state=open` listings come first, then the same
/// listings with `state=all` since the checkpoint. Without one there are only the `state=all`
/// listings with no `since`, which hold every open issue too. An empty trust list gives none.
pub fn queries(trust: &Trust, since: Option<&str>) -> Vec<IssueQuery> {
    let mut filters: Vec<(Vec<String>, Option<Login>)> = trust
        .labels
        .iter()
        .map(|label| (vec![label.clone()], None))
        .collect();
    if trust.r#match == TrustMatch::Any {
        filters.extend(
            trust
                .authors
                .iter()
                .map(|author| (Vec::new(), Some(author.clone()))),
        );
    }
    let listing = |state: IssueState, since: Option<&str>| {
        filters
            .iter()
            .map(move |(labels, creator)| IssueQuery {
                state,
                since: since.map(str::to_owned),
                labels: labels.clone(),
                creator: creator.clone(),
            })
            .collect::<Vec<_>>()
    };
    match since {
        Some(since) => {
            let mut queries = listing(IssueState::Open, None);
            queries.extend(listing(IssueState::All, Some(since)));
            queries
        }
        None => listing(IssueState::All, None),
    }
}

/// How many pages of closed pull requests a sweep reads per code repository.
pub const CLOSED_PULL_PAGES: u32 = 3;

/// How long after its close an unlinked pull row is kept, in seconds.
pub const CLOSED_WINDOW_SECS: u64 = 86_400;

/// Lists a code repository's pull requests, for the sweep's pull listing.
pub trait PullListing: Send + Sync {
    /// Why a listing failed.
    type Error: std::error::Error + Send + Sync + 'static;

    /// The pull requests of `repository` (`owner/name`) in `state`, most recently updated
    /// first, from at most `max_pages` pages, read under the project's loaded `settings`.
    fn list_pulls(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        state: PullState,
        max_pages: u32,
    ) -> impl Future<Output = Result<Vec<PullSummary>, Self::Error>> + Send;
}

/// What the sweep of one project reads: its repository, its listing, its checkpoints, its
/// trust, its code repositories and whether it evaluates.
pub struct SweepProject<L, C> {
    /// The tracker repository, `owner/name`, which keys the checkpoint.
    pub repository: String,
    /// Lists the repository's issues.
    pub listing: Arc<L>,
    /// Keeps the checkpoint.
    pub store: Arc<C>,
    /// `tracker.ingest`: which issues are listed.
    pub trust: Trust,
    /// The project's code repositories, `owner/name` in any case, whose pull requests the pull
    /// listing reads.
    pub code_repositories: Vec<String>,
    /// Whether the project plans `evaluate` jobs: false for one without `tracker.state`, which
    /// gets `reconcile` and `reconcile_pull` jobs only.
    pub evaluates: bool,
}

/// Runs `sweep` jobs for each project it serves.
pub struct SweepHandler<L, C, D, P> {
    queue: PgJobQueue,
    dag: Arc<D>,
    pulls: Arc<P>,
    admission: ProjectAdmission,
    projects: Served<SweepProject<L, C>>,
}

impl<L, C, D, P> std::fmt::Debug for SweepHandler<L, C, D, P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SweepHandler")
            .field("projects", &self.projects.projects())
            .finish_non_exhaustive()
    }
}

impl<L, C, D, P> SweepHandler<L, C, D, P> {
    /// The handler of the projects of `projects`, planning on `queue`, reading the DAG `dag`,
    /// listing pull requests with `pulls` under each project's settings in `admission`.
    pub fn new(
        queue: PgJobQueue,
        dag: D,
        pulls: Arc<P>,
        admission: ProjectAdmission,
        projects: impl IntoIterator<Item = (ProjectId, SweepProject<L, C>)>,
    ) -> Self {
        let table = Served::default();
        for (project, sweep) in projects {
            table.set(&project, sweep);
        }
        Self::shared(queue, dag, pulls, admission, table)
    }

    /// The handler of the projects `projects` holds when each job runs, planning on `queue`,
    /// reading the DAG `dag`, listing pull requests with `pulls` under each project's settings
    /// in `admission`.
    pub fn shared(
        queue: PgJobQueue,
        dag: D,
        pulls: Arc<P>,
        admission: ProjectAdmission,
        projects: Served<SweepProject<L, C>>,
    ) -> Self {
        Self {
            queue,
            dag: Arc::new(dag),
            pulls,
            admission,
            projects,
        }
    }
}

/// What one sweep's issue and open pull request listings gave.
struct Listed {
    issues: Vec<IssueNumber>,
    /// The open pull requests whose head branch names an issue; none for a project that does
    /// not evaluate.
    pulls: Vec<IssueNumber>,
    /// The checkpoint the listings ran with.
    since: Option<String>,
    date: Option<String>,
    clean: bool,
}

/// Loads the checkpoint and runs the listings of `sweep`. A failed checkpoint read lists with no
/// `since`; it and a failed listing each make the sweep not clean. The open pull requests are
/// listed only when the project evaluates.
async fn list<L: Listing, C: CheckpointStore>(sweep: &SweepProject<L, C>) -> Listed {
    let repository = sweep.repository.as_str();
    let mut clean = true;
    let since = match sweep.store.load(repository).await {
        Ok(since) => since,
        Err(error) => {
            tracing::warn!(target: "state_sync", repository, %error,
                "the sweep's checkpoint cannot be read, so it lists everything");
            clean = false;
            None
        }
    };
    let mut date = None;
    let mut seen = HashSet::new();
    let mut issues = Vec::new();
    for query in queries(&sweep.trust, since.as_deref()) {
        match sweep.listing.list_issues(&query).await {
            Ok(list) => {
                date.get_or_insert(list.date);
                for issue in list.issues {
                    if seen.insert(issue.number.0) {
                        issues.push(issue.number);
                    }
                }
            }
            Err(error) => {
                tracing::warn!(target: "state_sync", repository, ?query, %error,
                    "a sweep listing failed, so the checkpoint is not moved");
                clean = false;
            }
        }
    }
    let mut pulls = Vec::new();
    if sweep.evaluates {
        match sweep.listing.list_open_pulls().await {
            Ok(listed) => {
                for pull in listed {
                    if seen.insert(pull.number.0) {
                        pulls.push(IssueNumber(pull.number.0));
                    }
                }
            }
            Err(error) => {
                tracing::warn!(target: "state_sync", repository, %error,
                    "the sweep's pull request listing failed, so the checkpoint is not moved");
                clean = false;
            }
        }
    }
    Listed {
        issues,
        pulls,
        since,
        date,
        clean,
    }
}

/// What one run planned, and whether it stayed clean.
struct Run {
    queue: PgJobQueue,
    project: ProjectId,
    /// The distinct jobs planned, in the order first planned.
    planned: Vec<JobId>,
    seen: HashSet<JobId>,
    clean: bool,
}

impl Run {
    /// Notes `coalesced`: a cancelled or refused holder makes the run not clean, and any other
    /// job is planned once.
    fn note(&mut self, coalesced: &Coalesced) {
        match coalesced {
            Coalesced::Unchanged(_) => self.clean = false,
            other => {
                if self.seen.insert(other.job().clone()) {
                    self.planned.push(other.job().clone());
                }
            }
        }
    }

    /// Plans the pair of `key`, with [`Entry::swept`] when the project evaluates and the
    /// `reconcile` alone otherwise.
    async fn pair(&mut self, key: &ItemKey, evaluates: bool) -> Result<(), PgJobQueueError> {
        let entry = evaluates.then(Entry::swept);
        let pair = plan_pair(&self.queue, key, entry.as_ref(), SWEEP_PRIORITY).await?;
        self.note(&pair.reconcile);
        if let Some(evaluate) = &pair.evaluate {
            self.note(evaluate);
        }
        Ok(())
    }

    /// Plans the `evaluate` of pull request `number` with the PR cause.
    async fn pull_evaluate(&mut self, number: IssueNumber) -> Result<(), PgJobQueueError> {
        let coalesced = plan_evaluate(
            &self.queue,
            &self.project,
            number,
            &Entry::pull(),
            SWEEP_PRIORITY,
        )
        .await?;
        self.note(&coalesced);
        Ok(())
    }

    /// Plans the `reconcile` of `key` alone.
    async fn reconcile(&mut self, key: &ItemKey) -> Result<(), PgJobQueueError> {
        let coalesced = self
            .queue
            .coalesce_raising(reconcile_job(key, SWEEP_PRIORITY))
            .await?;
        self.note(&coalesced);
        Ok(())
    }

    /// Plans the `reconcile_pull` of `key`.
    async fn reconcile_pull(&mut self, key: &PullKey) -> Result<(), PgJobQueueError> {
        let coalesced = self
            .queue
            .coalesce_raising(reconcile_pull_job(key, SWEEP_PRIORITY))
            .await?;
        self.note(&coalesced);
        Ok(())
    }
}

/// `time` as whole seconds after the Unix epoch; `None` before it.
fn seconds(time: SystemTime) -> Option<u64> {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .map(|since| since.as_secs())
}

/// Whether `listed` needs a `reconcile_pull` against its row `stored`: it has no row, its row
/// holds no `updated_at`, its own time cannot be read, or it is later than the row's.
fn moved(listed: &PullSummary, stored: Option<&PullStamp>) -> bool {
    let Some(stored) = stored.and_then(|stamp| stamp.updated_at) else {
        return true;
    };
    match (parse_utc_seconds(&listed.updated_at), seconds(stored)) {
        (Some(listed), Some(stored)) => listed > stored,
        _ => true,
    }
}

/// Whether a closed pull request updated at `updated_at` is left out of what a sweep with the
/// checkpoint `since` plans: it was updated before the checkpoint. A time that cannot be read
/// keeps it in.
fn before_checkpoint(updated_at: &str, since: Option<&str>) -> bool {
    match (
        parse_utc_seconds(updated_at),
        since.and_then(parse_utc_seconds),
    ) {
        (Some(updated), Some(since)) => updated < since,
        _ => false,
    }
}

/// What the pull listing of one run leaves for the deletion.
struct PullsListed {
    /// The repositories, folded to ASCII lower case, whose open and closed listings answered.
    answered: HashSet<String>,
    /// The pull rows the run planned a `reconcile_pull` for.
    planned: HashSet<PullKey>,
    stamps: Vec<PullStamp>,
}

/// Lists the pull requests of `repositories` (folded) under the project's `settings` and plans
/// the `reconcile_pull` of each one that `moved` against the project's pull stamps. A failed
/// stamp read lists nothing; without settings no repository is listed, and none answers.
async fn list_pulls<D: ItemDag, P: PullListing>(
    run: &mut Run,
    dag: &D,
    pulls: &P,
    settings: Option<&AdmissionSettings>,
    repositories: &[String],
    since: Option<&str>,
) -> Result<Option<PullsListed>, PgJobQueueError> {
    let stamps = match dag.pull_stamps(&run.project).await {
        Ok(stamps) => stamps,
        Err(error) => {
            tracing::warn!(target: "state_sync", project = run.project.0, %error,
                "the sweep cannot read the pull rows, so it lists no pull request");
            run.clean = false;
            return Ok(None);
        }
    };
    let by_key: BTreeMap<&PullKey, &PullStamp> =
        stamps.iter().map(|stamp| (&stamp.key, stamp)).collect();
    let mut answered = HashSet::new();
    let mut planned = HashSet::new();
    let Some(settings) = settings else {
        if !repositories.is_empty() {
            tracing::warn!(target: "state_sync", project = run.project.0,
                "the project's settings have not loaded, so the sweep lists no pull request");
            run.clean = false;
        }
        return Ok(Some(PullsListed {
            answered,
            planned,
            stamps,
        }));
    };
    for repository in repositories {
        let mut listed = Vec::new();
        let mut ok = true;
        for (state, pages) in [
            (PullState::Open, MAX_PAGES),
            (PullState::Closed, CLOSED_PULL_PAGES),
        ] {
            match pulls.list_pulls(repository, settings, state, pages).await {
                Ok(found) => listed.extend(found.into_iter().filter(|pull| {
                    state == PullState::Open || !before_checkpoint(&pull.updated_at, since)
                })),
                Err(error) => {
                    tracing::warn!(target: "state_sync", repository, ?state, %error,
                        "a sweep pull request listing failed, so the checkpoint is not moved");
                    ok = false;
                }
            }
        }
        if ok {
            answered.insert(repository.clone());
        } else {
            run.clean = false;
        }
        for pull in listed {
            let key = PullKey::new(
                run.project.clone(),
                repository.as_str(),
                pull.number.clone(),
            );
            if !planned.contains(&key) && moved(&pull, by_key.get(&key).copied()) {
                run.reconcile_pull(&key).await?;
                planned.insert(key);
            }
        }
    }
    Ok(Some(PullsListed {
        answered,
        planned,
        stamps,
    }))
}

/// Whether the pull row closed at `closed_at` is more than [`CLOSED_WINDOW_SECS`] before
/// `date`, both on GitHub's clock.
fn past_window(closed_at: Option<SystemTime>, date: u64) -> bool {
    closed_at
        .and_then(seconds)
        .is_some_and(|closed| date.saturating_sub(closed) > CLOSED_WINDOW_SECS)
}

/// Deletes, in one locked transaction, each unlinked pull row of `listed` closed more than
/// [`CLOSED_WINDOW_SECS`] before `date`, of a repository whose listings both answered or that
/// is not among `configured` (folded), unless the run planned its `reconcile_pull`. Each
/// candidate is read again under the lock and deleted only while it still qualifies. Gives
/// whether the deletion succeeded.
async fn delete_stale<D: ItemDag>(
    dag: &D,
    listed: &PullsListed,
    configured: &[String],
    date: u64,
) -> bool {
    let candidates: Vec<&PullKey> = listed
        .stamps
        .iter()
        .filter(|stamp| {
            let repository = stamp.key.repository();
            !stamp.linked
                && past_window(stamp.closed_at, date)
                && (listed.answered.contains(repository)
                    || !configured.iter().any(|known| known == repository))
                && !listed.planned.contains(&stamp.key)
        })
        .map(|stamp| &stamp.key)
        .collect();
    if candidates.is_empty() {
        return true;
    }
    let result = async {
        let mut tx = dag.begin().await?;
        for key in candidates {
            let Some(stored) = tx.pull(key).await? else {
                continue;
            };
            if stored.row.item.is_none() && past_window(stored.row.facts.closed_at, date) {
                tx.delete_pull(key).await?;
            }
        }
        tx.commit().await
    }
    .await;
    match result {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(target: "state_sync", %error,
                "the sweep cannot delete the old pull rows, so the checkpoint is not moved");
            false
        }
    }
}

/// The project's code repositories folded to ASCII lower case, as [`PullKey::new`] folds a pull
/// row's, each once in the order given.
fn folded(repositories: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    repositories
        .iter()
        .map(|repository| repository.to_ascii_lowercase())
        .filter(|repository| seen.insert(repository.clone()))
        .collect()
}

impl<L, C, D, P> PlaneJobHandler for SweepHandler<L, C, D, P>
where
    L: Listing + 'static,
    C: CheckpointStore + 'static,
    D: ItemDag + 'static,
    P: PullListing + 'static,
{
    /// Lists and plans as the module documentation says and, when the run is clean, inserts its
    /// `sweep_commit` with its edges in one call and deletes the previous commit. Completes to
    /// run again after [`SWEEP_INTERVAL`], its payload naming its last commit. A queue error, or
    /// a job of a project it does not serve, fails the attempt.
    fn run(&self, job: Job) -> HandlerFuture {
        let queue = self.queue.clone();
        let dag = Arc::clone(&self.dag);
        let pulls = Arc::clone(&self.pulls);
        let scope = match &job.scope {
            JobScope::Service(ServiceScope {
                project,
                issue: None,
            }) => self
                .projects
                .get(project)
                .map(|sweep| (project.clone(), sweep, self.admission.get(project))),
            _ => None,
        };
        Box::pin(async move {
            let Some((project, sweep, admission)) = scope else {
                return Err(AttemptFailure::failed());
            };
            let failed = |_| AttemptFailure::failed();
            let listed = list(&sweep).await;
            let mut run = Run {
                queue: queue.clone(),
                project: project.clone(),
                planned: Vec::new(),
                seen: HashSet::new(),
                clean: listed.clean,
            };
            let tracker = sweep.repository.to_ascii_lowercase();
            let mut paired = HashSet::new();
            for number in listed.issues {
                let key = ItemKey::new(project.clone(), tracker.as_str(), number);
                run.pair(&key, sweep.evaluates).await.map_err(failed)?;
                paired.insert(key);
            }
            for number in listed.pulls {
                run.pull_evaluate(number).await.map_err(failed)?;
            }
            match dag.active_set(&project).await {
                Ok(active) => {
                    for item in active {
                        if paired.contains(&item.key) {
                            continue;
                        }
                        if item.full && item.key.repository() == tracker {
                            run.pair(&item.key, sweep.evaluates).await.map_err(failed)?;
                        } else {
                            run.reconcile(&item.key).await.map_err(failed)?;
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(target: "state_sync", repository = sweep.repository, %error,
                        "the sweep cannot read the active set, so the checkpoint is not moved");
                    run.clean = false;
                }
            }
            let configured = folded(&sweep.code_repositories);
            let settings = match &admission {
                AdmissionLookup::Loaded(settings) => Some(&**settings),
                AdmissionLookup::NotLoaded => None,
            };
            let pulls_listed = list_pulls(
                &mut run,
                &*dag,
                &*pulls,
                settings,
                &configured,
                listed.since.as_deref(),
            )
            .await
            .map_err(failed)?;
            let date = listed.date.as_deref().and_then(parse_utc_seconds);
            if let (Some(pulls_listed), Some(date)) = (pulls_listed, date)
                && !delete_stale(&*dag, &pulls_listed, &configured, date).await
            {
                run.clean = false;
            }
            let previous = last_commit(&job.payload);
            let mut commit = previous.clone();
            if run.clean
                && let Some(date) = listed.date
            {
                let edges = run
                    .planned
                    .into_iter()
                    .map(|blocker| NewEdge {
                        blocked: EdgeEnd::New(0),
                        blocker: EdgeEnd::Live(blocker),
                        reason: BlockReason::Pipeline,
                    })
                    .collect();
                let new_commit = NewJob {
                    scope: NewJobScope::Service(ServiceScope {
                        project: project.clone(),
                        issue: None,
                    }),
                    kind: Kind::Job(JobKind::SweepCommit),
                    executor: Executor::Plane,
                    requirements: Value::Object(Map::new()),
                    payload: commit_payload(&date),
                    priority: 0,
                    delay: Duration::ZERO,
                    coalesce_key: None,
                };
                let id = queue
                    .insert(vec![new_commit], edges)
                    .await
                    .map_err(failed)?
                    .into_iter()
                    .next()
                    .ok_or_else(AttemptFailure::failed)?;
                if let Some(previous) = previous {
                    queue.delete(vec![previous]).await.map_err(failed)?;
                }
                commit = Some(id);
            } else {
                tracing::warn!(target: "state_sync", repository = sweep.repository,
                    "the sweep is not clean, so it plans no checkpoint");
            }
            let base =
                commit.map_or_else(|| Value::Object(Map::new()), |id| json!({ "commit": id.0 }));
            Ok(Done {
                usage: Value::Null,
                successors: Successors {
                    repeat_after: Some(SWEEP_INTERVAL),
                    carry: Some(Carry {
                        taken: job.payload,
                        base,
                    }),
                    ..Successors::default()
                },
            })
        })
    }

    fn reopen_exhausted(&self) -> Option<Duration> {
        Some(PENDING_RETRY)
    }
}

/// Runs `sweep_commit` jobs: stores each one's checkpoint for its project.
pub struct SweepCommitHandler<C> {
    projects: Served<(String, Arc<C>)>,
}

impl<C> std::fmt::Debug for SweepCommitHandler<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SweepCommitHandler")
            .field("projects", &self.projects.projects())
            .finish()
    }
}

impl<C> SweepCommitHandler<C> {
    /// The handler of the projects of `projects`, each with its repository, `owner/name`, which
    /// keys its checkpoint, and its checkpoint store.
    pub fn new(projects: impl IntoIterator<Item = (ProjectId, String, Arc<C>)>) -> Self {
        let table = Served::default();
        for (project, repository, store) in projects {
            table.set(&project, (repository, store));
        }
        Self::shared(table)
    }

    /// The handler of the projects `projects` holds when each job runs, each with its
    /// repository, which keys its checkpoint, and its checkpoint store.
    pub fn shared(projects: Served<(String, Arc<C>)>) -> Self {
        Self { projects }
    }
}

impl<C: CheckpointStore + 'static> PlaneJobHandler for SweepCommitHandler<C> {
    /// Advances the project's checkpoint to the job's `since`. A job of a project it does not
    /// serve, a payload with no `since` and a store error each fail the attempt.
    fn run(&self, job: Job) -> HandlerFuture {
        let scope = match &job.scope {
            JobScope::Service(ServiceScope { project, .. }) => {
                self.projects.get(project).map(|served| {
                    let (repository, store) = &*served;
                    (repository.clone(), Arc::clone(store))
                })
            }
            _ => None,
        };
        let since = commit_since(&job.payload).map(str::to_owned);
        Box::pin(async move {
            let (Some((repository, store)), Some(since)) = (scope, since) else {
                return Err(AttemptFailure::failed());
            };
            store.advance(&repository, &since).await.map_err(|error| {
                tracing::warn!(target: "state_sync", repository, %error,
                        "the sweep's checkpoint cannot be stored");
                AttemptFailure::failed()
            })?;
            Ok(Done {
                usage: json!({ "since": since }),
                successors: Successors::default(),
            })
        })
    }

    fn reopen_exhausted(&self) -> Option<Duration> {
        Some(PENDING_RETRY)
    }
}
