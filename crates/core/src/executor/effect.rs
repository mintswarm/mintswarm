//! The `effect` handler: runs the two actions a project's effect jobs have, `sync_assignment`,
//! the assignment job, which brings an issue's assignees in line with its interactions, and
//! `neutralise_body`, the body rewrite job, which writes a tracking item's body with its source
//! references neutralised.
//!
//! ## The assignment job
//!
//! The queue plans the job in each transaction that opens or ends an interaction that assigns
//! someone (`queue/assignees.rs`). The payload names the interactions the job acts for, and a
//! run reads who they list and which are open when it starts, so a merge or a late run never acts
//! on old facts:
//!
//! 1. The issue's open interactions and the ones the payload names are compared with
//!    [`mintswarm_domain::assignees::changes`]: the people of an open one are assigned, and those
//!    that only ended ones list are removed.
//! 2. In a project with `tracker.state`, a run with people to remove or to restore reads the
//!    issue's `msw-state`. While it is `awaiting approval`, the approver is assigned with no
//!    interaction to show for it, so nobody is removed. A failed read removes nobody either.
//! 3. The people to assign are assigned, and then those to remove are removed, as far as the
//!    plane made their assignment. A failure is kept to the end, so a login the tracker does not
//!    accept never keeps somebody else assigned.
//!
//! **Removals are recorded first.** An approval may begin while the job removes its approver. In a
//! project with `tracker.state` the run therefore writes whom it is about to remove into its own
//! job, and removes them only when the answer is [`Coalesced::Rerun`]: the job is still leased,
//! and runs once more. That run reads `msw-state` after the removal, and assigns the recorded
//! people again when an approval is awaited. The records stay in the payload until a run
//! completes, so a partial removal, a failure or a crash loses nobody.
//!
//! ## The body rewrite job
//!
//! Reconcile plans the job (`queue/body_rewrite.rs`) with the body to write and the digest of the
//! body it read. A run:
//!
//! 1. takes the project's tracker with [`TrackerHandles::tracking`], before any read;
//! 2. reads the issue's body, and completes with no write when the tracker no longer has the
//!    issue, deleted or transferred;
//! 3. completes with no write when the body's digest is not the payload's `seen`: a person edited
//!    it since reconcile read it, and that edit raises its own reconcile;
//! 4. otherwise writes the payload's body with [`IssueBodies::rewrite_issue_body`], and also
//!    completes when the write finds no such issue.
//!
//! Its completion carries nothing, so a plan merged during the attempt re-opens the job with the
//! newer payload. Any other failure fails the attempt as [`attempt_failure`] gives it, so a rate
//! limit keeps the host's wait.
//!
//! ## Both jobs
//!
//! **The write handle is resolved on every run.** Before any read, a run takes the project's
//! tracker from its handle registry with [`TrackerHandles::tracking`]. A project whose tracker key
//! is a source tracker's is refused under the never-retry class ([`tracking_failure`]): one
//! attempt, and the job is never taken again.
//!
//! Every other failure may be retried, and an exhausted job is re-opened [`PENDING_RETRY`] later.
//! A job with an action the handler does not know fails before any read or tracker call, so it
//! waits for a plane that knows it.

use std::sync::Arc;
use std::time::Duration;

use mintswarm_config::{AWAITING_APPROVAL, StateSettings};
use mintswarm_domain::assignees::{Changes, ListedInteraction, changes, contains};
use mintswarm_domain::field::{FieldError, FieldFinding, FieldRead};
use mintswarm_domain::ids::{IssueNumber, ProjectId, TrackerKey};
use mintswarm_domain::tracker::{
    AssignmentReason, Assignments, Fields, IssueBodies, Login, TrackerBase,
};
use mintswarm_proto::job::queue::{
    AttemptFailure, Carry, Coalesced, Job, JobScope, ServiceScope, Successors,
};
use serde_json::Value;

use super::{Done, HandlerFuture, PlaneJobHandler, tracking_failure};
use crate::queue::{
    Asked, NEUTRALISE_BODY, PgJobQueue, PgJobQueueError, Rewrite, SYNC_ASSIGNMENT, action,
    body_digest, idle_payload,
};
use crate::state_sync::Served;
use crate::state_sync::queue::PENDING_RETRY;
use crate::tracker::handles::TrackerHandles;
use crate::tracker::{ReadFailure, ReadFailureKind, attempt_failure};

/// What the `effect` handler acts on for one project.
#[derive(Debug)]
pub struct EffectProject<T> {
    /// The project's handle registry, which each run takes its tracker from.
    pub trackers: Arc<TrackerHandles<T>>,
    /// The key of the tracker the project's assignments are made on, its decision tracker.
    pub tracker_key: TrackerKey,
    /// The project's `tracker.state`; without it the project awaits no approval on the tracker.
    pub state: Option<StateSettings>,
}

/// Runs `effect` jobs with the [`EffectProject`] of each project it serves.
#[derive(Debug)]
pub struct EffectHandler<T> {
    queue: PgJobQueue,
    projects: Served<EffectProject<T>>,
}

impl<T> EffectHandler<T> {
    /// The handler of the projects `projects` holds when each job runs, a table its builder keeps
    /// setting entries in, reading and recording on `queue`.
    pub fn shared(queue: PgJobQueue, projects: Served<EffectProject<T>>) -> Self {
        Self { queue, projects }
    }
}

/// Why a step of a run failed.
#[derive(Debug, thiserror::Error)]
enum SyncError<E: std::error::Error + 'static> {
    /// A queue call failed.
    #[error("the job queue failed")]
    Queue(#[from] PgJobQueueError),
    /// The issue's `msw-state` was not read.
    #[error("msw-state was not read")]
    State(#[source] FieldError),
    /// The tracker did not read or change the assignees.
    #[error("the tracker failed")]
    Tracker(#[source] E),
    /// The job took no record of the removal while leased: this attempt has lost its lease.
    #[error("the removal was not recorded: {0:?}")]
    NotRecorded(Coalesced),
}

/// One run of the assignment job of an issue.
struct AssignmentRun<T> {
    queue: PgJobQueue,
    project: ProjectId,
    issue: IssueNumber,
    entry: Arc<EffectProject<T>>,
    /// The write handle [`TrackerHandles::tracking`] gave for this run.
    tracker: Arc<T>,
}

impl<T> AssignmentRun<T>
where
    T: Fields + Assignments + Send + Sync + 'static,
{
    /// Does what `asked` asks for, as the module says, and gives whether every step succeeded.
    async fn sync(&self, asked: &Asked) -> bool {
        let mut wanted = match self.changes(asked).await {
            Ok(wanted) => wanted,
            Err(error) => {
                self.warn(&error);
                return false;
            }
        };
        let mut done = true;
        let mut awaited = false;
        if let Some(state) = &self.entry.state
            && !(wanted.remove.is_empty() && asked.restore.is_empty())
        {
            match self.awaits_approval(state).await {
                Ok(read) => awaited = read,
                Err(error) => {
                    self.warn(&error);
                    done = false;
                    wanted.remove.clear();
                }
            }
        }
        let wanted = wanted.under_approval(awaited, &asked.restore);
        for step in [
            self.assign(wanted.assign).await,
            self.remove(&wanted.remove).await,
        ] {
            if let Err(error) = step {
                self.warn(&error);
                done = false;
            }
        }
        done
    }

    /// The changes the issue's interactions ask for now.
    async fn changes(&self, asked: &Asked) -> Result<Changes, SyncError<T::Error>> {
        let listed: Vec<ListedInteraction> = self
            .queue
            .assigning_interactions(&self.project, &self.issue, &asked.interactions)
            .await?
            .into_iter()
            .map(|interaction| ListedInteraction {
                acted_for: asked.interactions.contains(&interaction.id),
                logins: interaction.logins,
                open: interaction.open,
            })
            .collect();
        Ok(changes(&listed))
    }

    /// Whether the issue's `msw-state` is `awaiting approval`, or has it among conflicting
    /// labels. An unset state and one `state` does not configure are not.
    async fn awaits_approval(&self, state: &StateSettings) -> Result<bool, SyncError<T::Error>> {
        let read = self
            .tracker
            .read_field(self.issue.clone(), &state.field_ref())
            .await;
        match read {
            Ok(FieldRead::Unset) | Err(FieldError::Field(FieldFinding::OptionUnmapped)) => {
                Ok(false)
            }
            Ok(FieldRead::Value(value)) => Ok(value.name == AWAITING_APPROVAL),
            Ok(FieldRead::Conflict(values)) => {
                Ok(values.iter().any(|value| value.name == AWAITING_APPROVAL))
            }
            Err(error) => Err(SyncError::State(error)),
        }
    }

    /// Assigns `people`, with no call for nobody.
    async fn assign(&self, people: Vec<Login>) -> Result<(), SyncError<T::Error>> {
        if people.is_empty() {
            return Ok(());
        }
        self.tracker
            .assign(self.issue.clone(), people, AssignmentReason::NeedsInput)
            .await
            .map_err(SyncError::Tracker)
    }

    /// Removes those of `people` whose assignment the plane made, recorded first in a project
    /// with `tracker.state`.
    async fn remove(&self, people: &[Login]) -> Result<(), SyncError<T::Error>> {
        if people.is_empty() {
            return Ok(());
        }
        let tracker = &self.tracker;
        let mut going = tracker
            .own_assignees(self.issue.clone())
            .await
            .map_err(SyncError::Tracker)?;
        going.retain(|login| contains(people, login));
        if going.is_empty() {
            return Ok(());
        }
        if self.entry.state.is_some() {
            let recorded = self
                .queue
                .record_removal(&self.project, &self.issue, &going)
                .await?;
            if !matches!(recorded, Coalesced::Rerun(_)) {
                return Err(SyncError::NotRecorded(recorded));
            }
        }
        tracker
            .release_named(self.issue.clone(), going)
            .await
            .map_err(SyncError::Tracker)
    }

    /// Logs a step's failure.
    fn warn(&self, error: &SyncError<T::Error>) {
        tracing::warn!(target: "effect", project = %self.project.0, issue = self.issue.0,
            %error, source = std::error::Error::source(error).map(tracing::field::display),
            "the assignment job failed");
    }
}

impl<T> EffectHandler<T>
where
    T: Fields + Assignments + IssueBodies + Send + Sync + 'static,
    <T as TrackerBase>::Error: ReadFailure,
{
    /// Runs the assignment job, as the module says.
    fn sync_assignment(&self, job: Job) -> HandlerFuture {
        let run = match &job.scope {
            JobScope::Service(ServiceScope {
                project,
                issue: Some(issue),
            }) => self.projects.get(project).map(|entry| {
                entry
                    .trackers
                    .tracking(&entry.tracker_key)
                    .map(|tracker| AssignmentRun {
                        queue: self.queue.clone(),
                        project: project.clone(),
                        issue: issue.clone(),
                        entry: Arc::clone(&entry),
                        tracker,
                    })
            }),
            _ => None,
        };
        Box::pin(async move {
            let run = match run {
                Some(Ok(run)) => run,
                Some(Err(error)) => return Err(tracking_failure(&error).into()),
                None => return Err(AttemptFailure::failed().into()),
            };
            if !run.sync(&Asked::of(&job.payload)).await {
                return Err(AttemptFailure::failed().into());
            }
            Ok(Done {
                usage: Value::Null,
                successors: Successors {
                    carry: Some(Carry {
                        taken: job.payload,
                        base: idle_payload(),
                    }),
                    ..Successors::default()
                },
                facts: Vec::new(),
            })
        })
    }

    /// Runs the body rewrite job, as the module says.
    fn neutralise_body(&self, job: Job) -> HandlerFuture {
        let run = match (&job.scope, Rewrite::of(&job.payload)) {
            (
                JobScope::Service(ServiceScope {
                    project,
                    issue: Some(issue),
                }),
                Some(rewrite),
            ) => self.projects.get(project).map(|entry| {
                entry
                    .trackers
                    .tracking(&entry.tracker_key)
                    .map(|tracker| BodyRun {
                        project: project.clone(),
                        issue: issue.clone(),
                        tracker,
                        rewrite,
                    })
            }),
            _ => None,
        };
        Box::pin(async move {
            let run = match run {
                Some(Ok(run)) => run,
                Some(Err(error)) => return Err(tracking_failure(&error).into()),
                None => return Err(AttemptFailure::failed().into()),
            };
            if let Err(error) = run.rewrite().await {
                tracing::warn!(target: "effect", project = %run.project.0, issue = run.issue.0,
                    %error, "the body rewrite job failed");
                return Err(attempt_failure(&error).into());
            }
            Ok(Done {
                usage: Value::Null,
                successors: Successors::default(),
                facts: Vec::new(),
            })
        })
    }
}

/// One run of the body rewrite job of an issue.
struct BodyRun<T> {
    project: ProjectId,
    issue: IssueNumber,
    /// The write handle [`TrackerHandles::tracking`] gave for this run.
    tracker: Arc<T>,
    /// What the payload asks for.
    rewrite: Rewrite,
}

impl<T> BodyRun<T>
where
    T: IssueBodies + Send + Sync + 'static,
    T::Error: ReadFailure,
{
    /// Reads the body and writes the payload's while it is the one reconcile read. An issue the
    /// tracker no longer has, and a body edited since, end the run with no write.
    async fn rewrite(&self) -> Result<(), T::Error> {
        let current = match self.tracker.read_issue_body(self.issue.clone()).await {
            Ok(current) => current,
            Err(error) if error.read_failure() == ReadFailureKind::NotFound => {
                self.skip("the issue is gone");
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        if body_digest(&current) != self.rewrite.seen {
            self.skip("the body changed since reconcile read it");
            return Ok(());
        }
        match self
            .tracker
            .rewrite_issue_body(self.issue.clone(), self.rewrite.body.clone())
            .await
        {
            Ok(_) => Ok(()),
            Err(error) if error.read_failure() == ReadFailureKind::NotFound => {
                self.skip("the issue is gone");
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// Logs a run that ends with no write, and why.
    fn skip(&self, why: &str) {
        tracing::info!(target: "effect", project = %self.project.0, issue = self.issue.0, why,
            "the body rewrite job wrote nothing");
    }
}

impl<T> PlaneJobHandler for EffectHandler<T>
where
    T: Fields + Assignments + IssueBodies + Send + Sync + 'static,
    <T as TrackerBase>::Error: ReadFailure,
{
    /// Runs the job's action. The attempt fails for an action the handler does not know or a
    /// payload it cannot read, for a job of a project it does not serve, and when a step of the
    /// run failed; it is refused, before any read, when the project's tracker key is a source's.
    /// Otherwise the job completes: an assignment job carrying only what was written into it
    /// during the run, a body rewrite job carrying nothing.
    fn run(&self, job: Job) -> HandlerFuture {
        match action(&job.payload) {
            Some(SYNC_ASSIGNMENT) => self.sync_assignment(job),
            Some(NEUTRALISE_BODY) => self.neutralise_body(job),
            _ => Box::pin(async { Err(AttemptFailure::failed().into()) }),
        }
    }

    fn reopen_exhausted(&self) -> Option<Duration> {
        Some(PENDING_RETRY)
    }
}
