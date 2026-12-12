//! The reconcile sweep, design §10: changes to open issues and their links missed while the
//! plane was down, or lost in a watch-log gap, are still applied. It never writes to a closed
//! issue, so a close whose delivery is lost is not written, and the issue keeps its `msw-state`
//! value and status.
//!
//! A sweep is a `sweep` job per project, under [`sweep_key`], planned by [`plan_sweep`] when the
//! project's settings load and whenever a delivery may not have reached the hand-off, and
//! repeating every [`SWEEP_INTERVAL`]. A plan during a sweep sets the job's `rerun`, so any number
//! of them give exactly one follow-up. The [`SweepHandler`] lists the trusted issues through a
//! [`Listing`] in the order [`queries`] gives, plans an `evaluate` job for each with
//! [`Entry::swept`], the state-sync cause [`Cause::Sweep`](super::rule::Cause::Sweep) and the
//! approvals cause, so a command posted while the plane was down is judged, at
//! [`SWEEP_PRIORITY`], below every other plane job. It then lists the open pull requests and
//! plans each one whose head branch names an issue ([`linked_issue`]) with the PR cause
//! ([`Entry::pull`]), so the keeper evaluates it. It evaluates nothing itself.
//!
//! When the checkpoint read and every listing, the pull request listing included, answered, no `evaluate` job it planned was
//! cancelled, and a listing gave a `Date`, it inserts one `sweep_commit` job carrying the first
//! listing's `Date`, blocked by a `pipeline` edge on each `evaluate` job it planned, with live-only
//! ends, so one already finished blocks nothing. The [`SweepCommitHandler`] runs it once every
//! one of them has finished, and stores the `Date` as the project's checkpoint through a
//! [`CheckpointStore`]. An evaluation that keeps failing keeps blocking its sweep's commit. Each
//! sweep that plans a commit deletes the previous one, which the sweep's payload names: the new
//! sweep lists the old one's issues and every open one, so the old commit is superseded.
//!
//! Every handler fails the attempt for a project it does not serve, and its exhausted jobs are
//! re-opened [`PENDING_RETRY`] later. Each reads its projects from a [`Served`] table, which
//! [`SweepHandler::shared`] and [`SweepCommitHandler::shared`] take from a caller that fills it
//! as projects load.

use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use mintswarm_config::{Trust, TrustMatch};
use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId};
use mintswarm_domain::tracker::Login;
use mintswarm_github::{IssueList, IssueQuery, IssueState, PullSummary};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AttemptFailure, Carry, Coalesced, EdgeEnd, Job, JobQueue, JobScope, NewEdge, NewJob,
    NewJobScope, ServiceScope, Successors,
};
use mintswarm_proto::job::v1::{BlockReason, Executor, JobKind};
use serde_json::{Map, Value, json};

use super::Served;
use super::queue::{Entry, PENDING_RETRY, SWEEP_PRIORITY, plan_evaluate};
use super::store::CheckpointStore;
use crate::executor::{Done, HandlerFuture, PlaneJobHandler};
use crate::keeper::checks::linked_issue;
use crate::queue::{PgJobQueue, PgJobQueueError};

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

/// Lists a repository's issues and open pull requests.
pub trait Listing: Send + Sync {
    /// Why a listing failed.
    type Error: std::error::Error + Send + Sync + 'static;

    /// The issues `query` asks for, with the tracker's clock at the first reply.
    fn list_issues(
        &self,
        query: &IssueQuery,
    ) -> impl Future<Output = Result<IssueList, Self::Error>> + Send;

    /// The open pull requests, most recently updated first, from at most
    /// [`MAX_PAGES`](mintswarm_github::MAX_PAGES) pages.
    fn list_open_pulls(&self)
    -> impl Future<Output = Result<Vec<PullSummary>, Self::Error>> + Send;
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

/// What the sweep of one project reads: its repository, its listing, its checkpoints and its
/// trust.
pub struct SweepProject<L, C> {
    /// The repository, `owner/name`, which keys the checkpoint.
    pub repository: String,
    /// Lists the repository's issues.
    pub listing: Arc<L>,
    /// Keeps the checkpoint.
    pub store: Arc<C>,
    /// `tracker.ingest`: which issues are listed.
    pub trust: Trust,
}

/// Runs `sweep` jobs for each project it serves.
pub struct SweepHandler<L, C> {
    queue: PgJobQueue,
    projects: Served<SweepProject<L, C>>,
}

impl<L, C> std::fmt::Debug for SweepHandler<L, C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SweepHandler")
            .field("projects", &self.projects.projects())
            .finish()
    }
}

impl<L, C> SweepHandler<L, C> {
    /// The handler of the projects of `projects`, planning on `queue`.
    pub fn new(
        queue: PgJobQueue,
        projects: impl IntoIterator<Item = (ProjectId, SweepProject<L, C>)>,
    ) -> Self {
        let table = Served::default();
        for (project, sweep) in projects {
            table.set(&project, sweep);
        }
        Self::shared(queue, table)
    }

    /// The handler of the projects `projects` holds when each job runs, planning on `queue`.
    pub fn shared(queue: PgJobQueue, projects: Served<SweepProject<L, C>>) -> Self {
        Self { queue, projects }
    }
}

/// What one sweep's listings gave.
struct Listed {
    issues: Vec<IssueNumber>,
    /// The open pull requests whose head branch names an issue.
    pulls: Vec<IssueNumber>,
    date: Option<String>,
    clean: bool,
}

/// Loads the checkpoint and runs the listings of `sweep`. A failed checkpoint read lists with no
/// `since`; it and a failed listing each make the sweep not clean.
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
    match sweep.listing.list_open_pulls().await {
        Ok(listed) => {
            for pull in listed {
                if linked_issue(&pull.head).is_some() && seen.insert(pull.number.0) {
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
    Listed {
        issues,
        pulls,
        date,
        clean,
    }
}

impl<L, C> PlaneJobHandler for SweepHandler<L, C>
where
    L: Listing + 'static,
    C: CheckpointStore + 'static,
{
    /// Lists, plans an `evaluate` job per listed issue and, when the sweep is clean, inserts its
    /// `sweep_commit` with its edges in one call and deletes the previous commit. Completes to
    /// run again after [`SWEEP_INTERVAL`], its payload naming its last commit. A queue error, or
    /// a job of a project it does not serve, fails the attempt.
    fn run(&self, job: Job) -> HandlerFuture {
        let queue = self.queue.clone();
        let scope = match &job.scope {
            JobScope::Service(ServiceScope {
                project,
                issue: None,
            }) => self
                .projects
                .get(project)
                .map(|sweep| (project.clone(), sweep)),
            _ => None,
        };
        Box::pin(async move {
            let Some((project, sweep)) = scope else {
                return Err(AttemptFailure::failed());
            };
            let failed = |_| AttemptFailure::failed();
            let listed = list(&sweep).await;
            let mut clean = listed.clean;
            let mut planned = Vec::with_capacity(listed.issues.len() + listed.pulls.len());
            let swept = Entry::swept();
            let pull = Entry::pull();
            let numbers = listed
                .issues
                .into_iter()
                .map(|issue| (issue, &swept))
                .chain(listed.pulls.into_iter().map(|pr| (pr, &pull)));
            for (number, entry) in numbers {
                match plan_evaluate(&queue, &project, number, entry, SWEEP_PRIORITY)
                    .await
                    .map_err(failed)?
                {
                    Coalesced::Unchanged(_) => clean = false,
                    coalesced => planned.push(coalesced.job().clone()),
                }
            }
            let previous = last_commit(&job.payload);
            let mut commit = previous.clone();
            if clean && let Some(date) = listed.date {
                let edges = planned
                    .into_iter()
                    .map(|evaluate| NewEdge {
                        blocked: EdgeEnd::New(0),
                        blocker: EdgeEnd::Live(evaluate),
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
