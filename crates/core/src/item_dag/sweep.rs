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
//! - **The issues.** It lists the tracker repository's issues that carry a trusted label through a
//!   [`Listing`](crate::tracker::Listing), a hundred a request, in the order [`queries`] gives:
//!   every one, open or closed, without a checkpoint, and the open ones plus every one updated
//!   since with one. One more batched query per trusted label reads the open ones' blockers and
//!   who set the label ([`BlockersListing`]). It then reads the repository's full rows, and who
//!   set the trusted label of at most [`SETTER_READS`] open issues that have no row and whose
//!   setter lies outside that query's window, and [`compare`]s: an issue gets jobs only when its
//!   row differs, when a rule asks for a check, or when it was updated since the last sweep's
//!   listing. They are the pair, its `reconcile` and the `evaluate` it blocks, or one of the
//!   two. An `evaluate` has [`Entry::swept`]: the state-sync cause
//!   [`Cause::Sweep`](crate::state_sync::rule::Cause::Sweep) and the approvals cause, so a
//!   command posted while the plane was down is judged. A project that does not evaluate, one
//!   without `tracker.state`, gets `reconcile` jobs alone. In an unchanged
//!   project only the open issues at `awaiting approval` or `plan approved` get one, so a sweep
//!   of it, a restart's included, costs its listings, the evaluations of those issues and of the
//!   open pull requests, and the reconciles of the stubs, below.
//! - **The open pull requests.** When the project evaluates, the sweep lists the open pull
//!   requests of the tracker repository and plans the `evaluate` of every one with the PR cause
//!   ([`Entry::pull`]), so the keeper evaluates it: it merges a pipeline pull request that is
//!   ready, and its skipped poster marks one into the work branch that no pipeline lands, a
//!   delivery lost while the plane was down included.
//! - **The active set's stubs.** It reads [`ItemDag::active_set`] and plans the `reconcile` of
//!   each of its rows that is not a full row of the tracker repository: the stubs that block an
//!   admitted open row, which no listing need give. The full rows are the comparison's.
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
//! When the checkpoint read, every listing, query and active set read, and the deletion
//! succeeded, no more than [`UNREAD_LIMIT`](compare::UNREAD_LIMIT) issues were left with unread
//! blockers to plan for, no job it planned was held by a cancelled or refused job, and a listing
//! gave a `Date`, the run is clean: it inserts one `sweep_commit` job carrying the
//! first listing's `Date`, blocked by a `pipeline` edge on each distinct `evaluate`,
//! `reconcile` and `reconcile_pull` job it planned, with live-only ends, so one already finished
//! blocks nothing. The [`SweepCommitHandler`] runs it once every one of them has finished, and
//! stores the `Date` as the project's checkpoint through a [`CheckpointStore`]. A job that keeps
//! failing keeps blocking its sweep's commit. Each sweep that plans a commit deletes the previous
//! one, which the sweep's payload names: the new sweep plans again whatever still differs, and
//! an evaluation still waiting stays on the queue, so the old commit is superseded.
//!
//! The `sweep` job's payload also names the `Date` of the last listing whose jobs are all on the
//! queue ([`last_listing`]), from which the next sweep takes the issues updated since
//! ([`Rule::Updated`](compare::Rule::Updated)); with none it takes them from the checkpoint. A
//! restart keeps the payload and the queued jobs, so a restart's sweep does not plan those
//! evaluations again even before the checkpoint moves. The `Date` moves on when every issue
//! listing succeeded and no listed issue's `evaluate` was held by a cancelled or refused job;
//! otherwise the old one stays, so nothing updated since it is passed over.
//!
//! **The log line.** Each run counts the GitHub requests it sends with a [`Meter`] and gives one
//! JSON line to its [`Sink`], with the quota left: see [`SweepHandler::run`]. It does not count
//! the requests the planned jobs make later. A failed listing, query, read or deletion gives a
//! line of its own.
//!
//! An attempt fails while the project's settings have not loaded, before it reads anything.
//!
//! Every handler fails the attempt for a project it does not serve, and its exhausted jobs are
//! re-opened [`PENDING_RETRY`] later. Each reads its projects from a [`Served`] table, which
//! [`SweepHandler::shared`] and [`SweepCommitHandler::shared`] take from a caller that fills it
//! as projects load.

pub mod compare;

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_config::{Eligibility, Trust};
use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId};
use mintswarm_domain::interaction::{EndingRule, Extent};
use mintswarm_domain::item_dag::pull::PullKey;
use mintswarm_domain::item_dag::{ItemKey, TrackedItem};
use mintswarm_domain::queue::RetryClass;
use mintswarm_domain::time::{format_utc_seconds, parse_utc_seconds};
use mintswarm_domain::tracker::LabelHistory;
use mintswarm_github::{
    IssueFilter, IssueQuery, IssueState, MAX_PAGES, Meter, OpenIssues, PullState, PullSummary,
};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AttemptFailure, Carry, Coalesced, EdgeEnd, Job, JobQueue, JobScope, NewEdge, NewJob,
    NewJobScope, ServiceScope, Successors,
};
use mintswarm_proto::job::v1::{BlockReason, Executor, JobKind};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Map, Value, json};

use super::trigger::reconcile_job;
use super::{
    ItemCursor, ItemDag, ItemFilter, ItemQuery, ItemSelect, LockedItems, PullStamp, TrackedItems,
    TrackedItemsError,
};
use crate::executor::reconcile::pull::reconcile_pull_job;
use crate::executor::{Done, HandlerFuture, PlaneJobHandler};
use crate::queue::{PgJobQueue, PgJobQueueError};
use crate::state_sync::Served;
use crate::state_sync::queue::{
    Entry, PENDING_RETRY, SWEEP_PRIORITY, Sink, plan_evaluate, plan_pair,
};
use crate::state_sync::store::CheckpointStore;
use crate::tracker::BlockersListing;
use crate::trust_permissions::{Roles, TrustRule};
use crate::watch::{
    AdmissionLookup, AdmissionSettings, ProjectAdmission, ProjectSenders, TRANSIENT_RETRY_MIN,
};
use compare::{Batch, Comparison, Jobs, ListedIssue, Rule, compare};

/// How long after a sweep its project is swept again.
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(3600);

/// The payload keys of a `sweep` job's last commit and last listing, and of a `sweep_commit`
/// job's checkpoint.
const COMMIT: &str = "commit";
const LISTED: &str = "listed";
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

/// The `Date` a `sweep` job's payload names, of the last listing whose jobs are all on the queue:
/// `{"listed": "<RFC 3339>"}`.
pub fn last_listing(payload: &Value) -> Option<&str> {
    payload.get(LISTED).and_then(Value::as_str)
}

/// The filters a sweep's issues are listed by under `trust`: each trusted label, in order. An
/// issue without one is never trusted, so no other listing is needed.
pub fn filters(trust: &Trust) -> Vec<IssueFilter> {
    let labels = trust.labels.iter().cloned();
    labels.map(IssueFilter::Label).collect()
}

/// The listings of one sweep under `trust`, in order, with the checkpoint `since`.
///
/// Each of the [`filters`] is one listing; the comparison judges who set the label. With a
/// checkpoint, the `state=open` listings come first, then the same listings with `state=all`
/// since the checkpoint. Without one there are only the `state=all` listings with no `since`,
/// which hold every open issue too. With no trusted label there is none.
pub fn queries(trust: &Trust, since: Option<&str>) -> Vec<IssueQuery> {
    let listing = |state: IssueState, since: Option<&str>| {
        filters(trust)
            .into_iter()
            .map(|IssueFilter::Label(label)| IssueQuery {
                state,
                since: since.map(str::to_owned),
                labels: vec![label],
                creator: None,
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

/// How many issues with no row a sweep reads the whole label history of, when its batch does not
/// show who set their trusted label.
pub const SETTER_READS: usize = 10;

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
    /// Lists the repository's issues and their blockers.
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
    senders: ProjectSenders,
    projects: Served<SweepProject<L, C>>,
    sink: Sink,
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
    /// listing pull requests with `pulls` under each project's settings in `admission`, and
    /// classing authors with `senders`.
    pub fn new(
        queue: PgJobQueue,
        dag: D,
        pulls: Arc<P>,
        admission: ProjectAdmission,
        senders: ProjectSenders,
        projects: impl IntoIterator<Item = (ProjectId, SweepProject<L, C>)>,
    ) -> Self {
        let table = Served::default();
        for (project, sweep) in projects {
            table.set(&project, sweep);
        }
        Self::shared(queue, dag, pulls, admission, senders, table)
    }

    /// The handler of the projects `projects` holds when each job runs, planning on `queue`,
    /// reading the DAG `dag`, listing pull requests with `pulls` under each project's settings
    /// in `admission`, classing authors with `senders` as `reconcile` does, and writing each line
    /// as a `tracing` event at info. The server's log does not keep that level, so `serve` always
    /// sets its own sink with [`with_sink`](Self::with_sink).
    pub fn shared(
        queue: PgJobQueue,
        dag: D,
        pulls: Arc<P>,
        admission: ProjectAdmission,
        senders: ProjectSenders,
        projects: Served<SweepProject<L, C>>,
    ) -> Self {
        Self {
            queue,
            dag: Arc::new(dag),
            pulls,
            admission,
            senders,
            projects,
            sink: Arc::new(|line: &str| tracing::info!(target: "state_sync", "{line}")),
        }
    }

    /// The handler writing each sweep's lines to `sink` instead.
    #[must_use]
    pub fn with_sink(mut self, sink: Sink) -> Self {
        self.sink = sink;
        self
    }
}

/// The lines one run gives, for its project.
struct Lines {
    sink: Sink,
    project: ProjectId,
    repository: String,
}

impl Lines {
    /// Says that `step` failed with `error`, which keeps the checkpoint where it is.
    fn failed(&self, step: &str, error: &dyn std::fmt::Display) {
        self.give(&json!({
            "at": format_utc_seconds(seconds(SystemTime::now()).unwrap_or_default()),
            "evaluator": "sweep",
            "project": self.project.0,
            "repository": self.repository,
            "outcome": "step_failed",
            "step": step,
            "detail": error.to_string(),
        }));
    }

    fn give(&self, line: &Value) {
        (self.sink)(&line.to_string());
    }
}

/// What one sweep's issue and open pull request listings gave.
struct Listed {
    /// Every issue listed, as the last listing that gave it did.
    issues: BTreeMap<IssueNumber, ListedIssue>,
    /// Whether every listing that gives the open issues answered.
    complete: bool,
    /// Whether every issue listing answered.
    answered: bool,
    /// The open issues' blockers, and who set each trusted label on them.
    open: OpenIssues,
    /// The trusted labels whose blockers query answered, and so says who set them.
    read_labels: Vec<String>,
    /// Every open pull request of the tracker repository; none for a project that does not
    /// evaluate.
    pulls: Vec<IssueNumber>,
    /// The checkpoint the listings ran with.
    since: Option<String>,
    date: Option<String>,
    clean: bool,
}

/// Loads the checkpoint and runs the listings of `sweep`, then its blockers queries. A failed
/// checkpoint read lists with no `since`; it and a failed listing or query each make the sweep
/// not clean. The open pull requests are listed only when the project evaluates.
async fn list<L: BlockersListing, C: CheckpointStore>(
    sweep: &SweepProject<L, C>,
    lines: &Lines,
) -> Listed {
    let mut clean = true;
    let since = match sweep.store.load(&sweep.repository).await {
        Ok(since) => since,
        Err(error) => {
            lines.failed("checkpoint read", &error);
            clean = false;
            None
        }
    };
    let mut listed = Listed {
        issues: BTreeMap::new(),
        complete: true,
        answered: true,
        open: OpenIssues::default(),
        read_labels: Vec::new(),
        pulls: Vec::new(),
        date: None,
        clean,
        since,
    };
    for query in queries(&sweep.trust, listed.since.as_deref()) {
        match sweep.listing.list_issues(&query).await {
            Ok(mut list) => {
                listed.date.get_or_insert(list.date);
                for issue in list.issues {
                    let details = list.details.remove(&issue.number).unwrap_or_default();
                    listed
                        .issues
                        .insert(issue.number.clone(), ListedIssue { issue, details });
                }
            }
            Err(error) => {
                lines.failed("issue listing", &error);
                listed.complete &= query.since.is_some();
                listed.answered = false;
                listed.clean = false;
            }
        }
    }
    for filter in filters(&sweep.trust) {
        match sweep.listing.list_issue_blockers(&filter).await {
            Ok(open) => {
                listed.open.merge(open);
                let IssueFilter::Label(label) = filter;
                listed.read_labels.push(label);
            }
            Err(error) => {
                lines.failed("blockers query", &error);
                listed.clean = false;
            }
        }
    }
    if sweep.evaluates {
        match sweep.listing.list_open_pulls().await {
            Ok(pulls) => {
                listed
                    .pulls
                    .extend(pulls.into_iter().map(|pull| IssueNumber(pull.number.0)));
            }
            Err(error) => {
                lines.failed("open pull request listing", &error);
                listed.clean = false;
            }
        }
    }
    listed
}

/// How many rows one page of [`full_rows`] holds.
const ROW_PAGE: usize = 500;

/// The full rows of `project` in its tracker repository, by number, with their children.
async fn full_rows<D: ItemDag>(
    dag: &D,
    project: &ProjectId,
) -> Result<BTreeMap<IssueNumber, TrackedItem>, TrackedItemsError> {
    let mut rows = BTreeMap::new();
    let mut after = None;
    loop {
        let page = dag
            .list(&ItemQuery {
                project: project.clone(),
                select: ItemSelect::Page {
                    filter: ItemFilter::default(),
                    after,
                    limit: ROW_PAGE,
                },
                incoming: true,
            })
            .await?;
        after = page.rows.last().map(|row| ItemCursor::of(&row.stored));
        rows.extend(page.rows.into_iter().map(|row| {
            let item = row.stored.item;
            (item.row.key.issue().clone(), item)
        }));
        if !page.more || after.is_none() {
            return Ok(rows);
        }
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
    /// Whether a listed issue's `evaluate` was held by a cancelled or refused job, so what it
    /// was planned for is not on the queue.
    evaluate_held: bool,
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

    /// Plans `jobs` for the issue of `key`, an `evaluate` with [`Entry::swept`].
    async fn issue(&mut self, key: &ItemKey, jobs: Jobs) -> Result<(), PgJobQueueError> {
        let entry = Entry::swept();
        let evaluate = match jobs {
            Jobs::Reconcile => return self.reconcile(key).await,
            Jobs::Pair => {
                let pair = plan_pair(&self.queue, key, Some(&entry), SWEEP_PRIORITY).await?;
                self.note(&pair.reconcile);
                pair.evaluate
            }
            Jobs::Evaluate => Some(
                plan_evaluate(
                    &self.queue,
                    &self.project,
                    key.issue().clone(),
                    &entry,
                    SWEEP_PRIORITY,
                )
                .await?,
            ),
        };
        if let Some(evaluate) = &evaluate {
            self.note(evaluate);
            self.evaluate_held |= matches!(evaluate, Coalesced::Unchanged(_));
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
/// stamp read lists nothing.
async fn list_pulls<D: ItemDag, P: PullListing>(
    run: &mut Run,
    lines: &Lines,
    dag: &D,
    pulls: &P,
    settings: &AdmissionSettings,
    repositories: &[String],
    since: Option<&str>,
) -> Result<Option<PullsListed>, PgJobQueueError> {
    let stamps = match dag.pull_stamps(&run.project).await {
        Ok(stamps) => stamps,
        Err(error) => {
            lines.failed("pull row read", &error);
            run.clean = false;
            return Ok(None);
        }
    };
    let by_key: BTreeMap<&PullKey, &PullStamp> =
        stamps.iter().map(|stamp| (&stamp.key, stamp)).collect();
    let mut answered = HashSet::new();
    let mut planned = HashSet::new();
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
                    lines.failed(&format!("pull request listing of {repository}"), &error);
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
    lines: &Lines,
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
            lines.failed("deletion of old pull rows", &error);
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

/// The roles `rule` reads of the known setters of the open listed issues' carried labels, none
/// when it looks no role up ([`TrustRule::looks_up`]).
async fn setter_roles(rule: &TrustRule, listed: &Listed) -> Roles {
    if !rule.looks_up() {
        return Roles::default();
    }
    let logins: Vec<_> = listed
        .issues
        .iter()
        .filter(|(_, entry)| compare::is_open(&entry.issue))
        .filter_map(|(number, entry)| {
            let setters = listed.open.setters.get(number)?;
            Some(TrustRule::setters_of(
                &rule.carried(&entry.issue.labels),
                setters,
            ))
        })
        .flatten()
        .collect();
    rule.roles_of(&logins).await
}

/// What one run reads and plans with, for the project it sweeps.
struct Sweep<L, C, D, P> {
    queue: PgJobQueue,
    dag: Arc<D>,
    pulls: Arc<P>,
    senders: ProjectSenders,
    settings: Arc<AdmissionSettings>,
    project: ProjectId,
    sweep: Arc<SweepProject<L, C>>,
    lines: Lines,
}

/// What a run read and chose, for its line.
#[derive(Default)]
struct Found {
    issues: usize,
    comparison: Comparison,
}

impl<L, C, D, P> Sweep<L, C, D, P>
where
    L: BlockersListing + LabelHistory,
    C: CheckpointStore,
    D: ItemDag,
    P: PullListing,
{
    /// Lists, compares and plans as the module documentation says, and gives the payload of the
    /// next `sweep`, after one whose payload is `payload`.
    async fn run(
        &self,
        payload: &Value,
        run: &mut Run,
        found: &mut Found,
    ) -> Result<Value, AttemptFailure> {
        let failed = |_| AttemptFailure::failed();
        let mut listed = list(&self.sweep, &self.lines).await;
        run.clean = listed.clean;
        found.issues = listed.issues.len();
        let rows = full_rows(&*self.dag, &self.project)
            .await
            .map_err(|error| {
                self.lines.failed("row read", &error);
                AttemptFailure::failed()
            })?;
        self.read_setters(&mut listed, &rows).await;
        let rule = self
            .settings
            .rule(self.senders.roles(&self.sweep.repository));
        let roles = setter_roles(&rule, &listed).await;
        let tracker = self.sweep.repository.to_ascii_lowercase();
        found.comparison = compare(&Batch {
            project: &self.project,
            repository: &tracker,
            settings: &self.settings,
            senders: &self.senders,
            rule: &rule,
            roles: &roles,
            evaluates: self.sweep.evaluates,
            listed: &listed.issues,
            complete: listed.complete,
            blockers: &listed.open.blockers,
            setters: &listed.open.setters,
            rows: &rows,
            updated_since: last_listing(payload).or(listed.since.as_deref()),
        });
        run.clean &= !found.comparison.over_limit;
        let mut planned = HashSet::new();
        for choice in &found.comparison.choices {
            let key = ItemKey::new(self.project.clone(), tracker.as_str(), choice.issue.clone());
            run.issue(&key, choice.jobs).await.map_err(failed)?;
            planned.insert(key);
        }
        for number in listed.pulls {
            run.pull_evaluate(number).await.map_err(failed)?;
        }
        match self.dag.active_set(&self.project).await {
            Ok(active) => {
                for item in active {
                    let compared = item.full && item.key.repository() == tracker;
                    if !compared && !planned.contains(&item.key) {
                        run.reconcile(&item.key).await.map_err(failed)?;
                    }
                }
            }
            Err(error) => {
                self.lines.failed("active set read", &error);
                run.clean = false;
            }
        }
        let configured = folded(&self.sweep.code_repositories);
        let pulls_listed = list_pulls(
            run,
            &self.lines,
            &*self.dag,
            &*self.pulls,
            &self.settings,
            &configured,
            listed.since.as_deref(),
        )
        .await
        .map_err(failed)?;
        let date = listed.date.as_deref().and_then(parse_utc_seconds);
        if let (Some(pulls_listed), Some(date)) = (pulls_listed, date)
            && !delete_stale(&self.lines, &*self.dag, &pulls_listed, &configured, date).await
        {
            run.clean = false;
        }
        let mut next = Map::new();
        if let Some(commit) = self.commit(payload, run, listed.date.as_deref()).await? {
            next.insert(COMMIT.to_owned(), commit.0.into());
        }
        let moves = listed.answered && !run.evaluate_held;
        let time = listed.date.as_deref().filter(|_| moves);
        if let Some(time) = time.or(last_listing(payload)) {
            next.insert(LISTED.to_owned(), time.into());
        }
        Ok(Value::Object(next))
    }

    /// Reads, into `listed`, who set the trusted labels of the open issues with no row in `rows`
    /// whose setter the batch did not show and no other label makes trusted, from each issue's
    /// whole label history: at most [`SETTER_READS`] issues, the most recently updated first. It
    /// asks only for labels whose query answered, so a failed query causes no read here. A failed
    /// read leaves its issue unread, and the run as clean as it was.
    async fn read_setters(&self, listed: &mut Listed, rows: &BTreeMap<IssueNumber, TrackedItem>) {
        // Unread setters are judged by name alone: a role read decides no more reads.
        let rule = self.settings.rule(None);
        let trust = rule.trust();
        let none = Roles::default();
        let mut asked: Vec<(Option<u64>, IssueNumber, Vec<String>)> = listed
            .issues
            .iter()
            .filter(|(number, entry)| {
                compare::is_open(&entry.issue)
                    && !rows.contains_key(number)
                    && compare::eligibility(&rule, &none, &entry.issue, &listed.open.setters)
                        == Eligibility::Unread
            })
            .filter_map(|(number, entry)| {
                let known = listed.open.setters.get(number);
                let mut labels = trust.carried(&entry.issue.labels);
                labels.retain(|label| {
                    let answered = |read: &String| read.eq_ignore_ascii_case(label);
                    known.is_none_or(|setters| setters.get(label).is_none())
                        && listed.read_labels.iter().any(answered)
                });
                let updated = entry.issue.updated_at.as_deref();
                let updated = updated.and_then(parse_utc_seconds);
                (!labels.is_empty()).then(|| (updated, number.clone(), labels))
            })
            .collect();
        asked.sort_by_key(|(updated, _, _)| Reverse(*updated));
        for (_, number, labels) in asked.into_iter().take(SETTER_READS) {
            let read = self
                .sweep
                .listing
                .read_label_setters(number.clone(), &labels);
            match read.await {
                Ok(setters) => listed
                    .open
                    .setters
                    .entry(number)
                    .or_default()
                    .merge(setters),
                Err(error) => {
                    let repository = self.sweep.repository.as_str();
                    tracing::warn!(target: "state_sync", repository, issue = number.0, %error,
                        "who set the issue's trusted label cannot be read, so it is passed over");
                }
            }
        }
    }

    /// Inserts the `sweep_commit` of a clean run that listed at `date`, with its edges, in one
    /// call, and deletes the previous commit `payload` names. Gives the commit the next sweep
    /// supersedes.
    async fn commit(
        &self,
        payload: &Value,
        run: &Run,
        date: Option<&str>,
    ) -> Result<Option<JobId>, AttemptFailure> {
        let previous = last_commit(payload);
        let Some(date) = date.filter(|_| run.clean) else {
            return Ok(previous);
        };
        let failed = |_| AttemptFailure::failed();
        let edges = run
            .planned
            .iter()
            .map(|blocker| NewEdge {
                blocked: EdgeEnd::New(0),
                blocker: EdgeEnd::Live(blocker.clone()),
                reason: BlockReason::Pipeline,
            })
            .collect();
        let commit = NewJob {
            scope: NewJobScope::Service(ServiceScope {
                project: self.project.clone(),
                issue: None,
            }),
            kind: Kind::Job(JobKind::SweepCommit),
            executor: Executor::Plane,
            requirements: Value::Object(Map::new()),
            payload: commit_payload(date),
            priority: 0,
            delay: Duration::ZERO,
            coalesce_key: None,
        };
        let id = self
            .queue
            .insert(vec![commit], edges)
            .await
            .map_err(failed)?
            .into_iter()
            .next()
            .ok_or_else(AttemptFailure::failed)?;
        if let Some(previous) = previous {
            let rule = EndingRule {
                ending: DeletionReason::Withdrawn,
                reason: "a later sweep superseded it".to_owned(),
                extent: Extent::Run,
            };
            self.queue
                .delete(vec![previous], rule)
                .await
                .map_err(failed)?;
        }
        Ok(Some(id))
    }

    /// The run's one line, after it ended `completed` or not, with what `meter` counted.
    fn line(&self, meter: &Meter, run: &Run, found: &Found, completed: bool) -> Value {
        let metered = meter.read();
        let quota: Map<String, Value> = metered
            .quotas
            .iter()
            .map(|(resource, quota)| {
                let left = json!({ "remaining": quota.remaining, "limit": quota.limit });
                (resource.clone(), left)
            })
            .collect();
        let choices = &found.comparison.choices;
        let chosen: Map<String, Value> = Rule::ALL
            .into_iter()
            .map(|rule| {
                let count = choices.iter().filter(|choice| choice.rule == rule).count();
                (rule.as_str().to_owned(), count.into())
            })
            .collect();
        json!({
            "evaluator": "sweep",
            "project": self.project.0,
            "repository": self.sweep.repository,
            "outcome": if completed { "swept" } else { "failed" },
            "clean": completed && run.clean,
            "requests": {
                "rest": metered.rest,
                "graphql": metered.graphql,
                "not_modified": metered.not_modified,
            },
            "quota": quota,
            "issues": found.issues,
            "unread_blockers": found.comparison.unread,
            "unread_setters": found.comparison.unread_setters,
            "chosen": chosen,
            "jobs": run.planned.len(),
        })
    }
}

impl<L, C, D, P> PlaneJobHandler for SweepHandler<L, C, D, P>
where
    L: BlockersListing + LabelHistory + 'static,
    C: CheckpointStore + 'static,
    D: ItemDag + 'static,
    P: PullListing + 'static,
{
    /// Lists, compares and plans as the module documentation says and, when the run is clean,
    /// inserts its `sweep_commit` with its edges in one call and deletes the previous commit.
    /// Completes to run again after [`SWEEP_INTERVAL`], its payload naming its last commit and
    /// last listing. A failed read of the DAG's rows, a queue error, a project whose settings
    /// have not loaded, or a job of a project it does not serve, fails the attempt.
    ///
    /// The run's JSON line holds:
    ///
    /// - `evaluator` (`sweep`), `project` and `repository`;
    /// - `outcome`: `swept`, or `failed` when the attempt failed; and `clean`;
    /// - `requests`: the `rest` and `graphql` requests the sweep sent, retries included, and
    ///   how many were answered 304, `not_modified`;
    /// - `quota`: per rate limit resource, `core` for REST and `graphql`, the lowest
    ///   `remaining` GitHub named and its `limit`;
    /// - `issues`, the number listed, `unread_blockers`, how many have unread blockers, and
    ///   `unread_setters`, how many have no row and a trusted label whose setter is unread, so
    ///   they were passed over;
    /// - `chosen`: how many issues each [`Rule`] chose, by its name;
    /// - `jobs`: the distinct jobs planned, pull requests' included.
    ///
    /// Each failed step gives a line of its own before it, with `at`, the time it was written,
    /// `outcome` `step_failed`, the `step` and a `detail`.
    fn run(&self, job: Job) -> HandlerFuture {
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
        let Some((project, sweep, admission)) = scope else {
            return Box::pin(async { Err(AttemptFailure::failed().into()) });
        };
        let AdmissionLookup::Loaded(settings) = admission else {
            return Box::pin(async {
                Err(AttemptFailure {
                    outcome: AttemptOutcomeKind::Failed,
                    retry_after: Some(TRANSIENT_RETRY_MIN),
                    class: RetryClass::Retryable,
                }
                .into())
            });
        };
        let sweep = Sweep {
            queue: self.queue.clone(),
            dag: Arc::clone(&self.dag),
            pulls: Arc::clone(&self.pulls),
            senders: self.senders.clone(),
            settings,
            lines: Lines {
                sink: Arc::clone(&self.sink),
                project: project.clone(),
                repository: sweep.repository.clone(),
            },
            project,
            sweep,
        };
        Box::pin(async move {
            let mut run = Run {
                queue: sweep.queue.clone(),
                project: sweep.project.clone(),
                planned: Vec::new(),
                seen: HashSet::new(),
                clean: true,
                evaluate_held: false,
            };
            let mut found = Found::default();
            let meter = Meter::new();
            let result = meter
                .scope(sweep.run(&job.payload, &mut run, &mut found))
                .await;
            sweep
                .lines
                .give(&sweep.line(&meter, &run, &found, result.is_ok()));
            Ok(Done {
                usage: Value::Null,
                successors: Successors {
                    repeat_after: Some(SWEEP_INTERVAL),
                    carry: Some(Carry {
                        taken: job.payload,
                        base: result?,
                    }),
                    ..Successors::default()
                },
                facts: Vec::new(),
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
    /// serve, a payload with no `since` and a store error each fail the attempt; a store error
    /// warns whether the checkpoint may be stored all the same, which the next attempt repeats
    /// safely.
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
                return Err(AttemptFailure::failed().into());
            };
            store.advance(&repository, &since).await.map_err(|error| {
                let warning = checkpoint_warning(C::may_have_committed(&error));
                tracing::warn!(target: "state_sync", repository, %error, "{warning}");
                AttemptFailure::failed()
            })?;
            Ok(Done {
                usage: json!({ "since": since }),
                successors: Successors::default(),
                facts: Vec::new(),
            })
        })
    }

    fn reopen_exhausted(&self) -> Option<Duration> {
        Some(PENDING_RETRY)
    }
}

/// The warning of a checkpoint that failed to advance: one whose write got no answer may be
/// stored all the same.
fn checkpoint_warning(may_have_committed: bool) -> &'static str {
    if may_have_committed {
        "the sweep's checkpoint may be stored; its commit got no answer"
    } else {
        "the sweep's checkpoint cannot be stored"
    }
}

#[cfg(test)]
mod tests {
    use super::checkpoint_warning;

    #[test]
    fn the_warning_says_whether_the_checkpoint_may_be_stored() {
        assert_eq!(
            checkpoint_warning(true),
            "the sweep's checkpoint may be stored; its commit got no answer"
        );
        assert_eq!(
            checkpoint_warning(false),
            "the sweep's checkpoint cannot be stored"
        );
    }
}
