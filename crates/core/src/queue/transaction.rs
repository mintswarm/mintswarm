//! The operations on jobs that a caller composes in one [`LockedTx`] with writes of its own,
//! beside [`PgJobQueue::end_leased_in`] and [`PgJobQueue::continue_in`]: ending, suspending and
//! re-opening a job, inserting, linking, replacing a payload and deleting, and the read of a
//! work item's jobs.
//!
//! Each refuses with an error. A job or fence in the wrong state is a [`JobRefusal`], found
//! before the operation's own first write; an insert's or a link's own error may come after one.
//! The operation cannot undo what was written, so the caller passes every error to
//! [`LockedTx::finish`], which rolls the whole transaction back.

use std::collections::HashMap;

use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId};
use mintswarm_domain::plane::Fence;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{Edge, Job, LoggedOutcome, NewEdge, NewJob};
use mintswarm_proto::job::v1::{JobKind, JobStatus};
use serde_json::Value;

use super::locked::LockedTx;
use super::postgres::{
    ChargedJob, JobRefusal, PgJobQueue, PgJobQueueError, delete_in, fenced_in, insert_in, link_in,
    log_ended_in, uncharged,
};
use super::rows::{self, get, job_id, job_key, json_text, to_bigint};
use super::sql;

/// What [`PgJobQueue::suspend_in`] left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SuspendedJob {
    /// The job.
    pub(crate) job: JobId,
    /// Whether an interaction blocks it. When false, its answer came first, or the caller has
    /// yet to write the interaction's edge: the job is not held back by one.
    pub(crate) waiting: bool,
}

/// What [`PgJobQueue::reopen_in`] does with the failures counted against the job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Attempts {
    /// Leaves them, and `rerun`: an exhausted job stays exhausted.
    Keep,
    /// Sets them to 0 and clears `rerun`: the job starts afresh.
    Reset,
}

/// A work item's live jobs, as [`PgJobQueue::item_jobs_in`] reads them.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ItemJobs {
    /// The jobs, oldest first.
    pub(crate) jobs: Vec<Job>,
    /// Every edge with one of the jobs at either end.
    pub(crate) edges: Vec<Edge>,
    /// The newest live `prepare` job.
    pub(crate) prepare: Option<JobId>,
    /// The newest live `release` job.
    pub(crate) release: Option<JobId>,
}

/// What decides whether an operation takes a job.
struct Standing {
    status: JobStatus,
    refused: bool,
    blocked: bool,
}

/// `refusal` as the store's error.
fn refused(refusal: JobRefusal) -> PgJobQueueError {
    PgJobQueueError::Refused(refusal)
}

/// How the jobs `keys` stand, by key; an absent job has no entry.
async fn standings_in(
    tx: &LockedTx,
    keys: &[i64],
) -> Result<HashMap<i64, Standing>, PgJobQueueError> {
    tx.query(sql::JOB_STANDINGS, &[&keys])
        .await?
        .iter()
        .map(|row| {
            let standing = Standing {
                status: rows::status(&get::<String>(row, 1)?)?,
                refused: get(row, 2)?,
                blocked: get(row, 3)?,
            };
            Ok((get(row, 0)?, standing))
        })
        .collect()
}

/// The key and standing of `job`, which is neither absent, leased nor cancelled.
async fn unleased_in(tx: &LockedTx, job: &JobId) -> Result<(i64, Standing), PgJobQueueError> {
    let gone = || refused(JobRefusal::Gone(job.clone()));
    let key = job_key(job).map_err(|_| gone())?;
    let standing = standings_in(tx, &[key])
        .await?
        .remove(&key)
        .ok_or_else(gone)?;
    match standing.status {
        JobStatus::Leased => Err(refused(JobRefusal::Leased(job.clone()))),
        JobStatus::Cancelled => Err(refused(JobRefusal::Cancelled(job.clone()))),
        _ => Ok((key, standing)),
    }
}

impl PgJobQueue {
    /// Ends a job that holds no lease, such as an answered interaction, an observed external
    /// fact or an exhausted job, and gives the ids of its successors, the `jobs` with their
    /// `edges`, which are written before it goes. No attempt ends, so none is logged. Refuses a
    /// job that is gone, leased, cancelled or still blocked.
    ///
    /// Every request coalesced into the job goes with its payload. `rerun` marks only those merged
    /// during an attempt, and the job goes even when it is set, where
    /// [`PgJobQueue::end_leased_in`] would re-open it. A caller that must keep the requests of a
    /// job with a coalesce key therefore, whatever `rerun` says, re-opens it with
    /// [`Attempts::Reset`] instead, or gives a successor the payload. That successor cannot have
    /// the job's coalesce key, which the job still holds when the successor is inserted.
    pub(crate) async fn end_unleased_in(
        tx: &LockedTx,
        job: &JobId,
        jobs: Vec<NewJob>,
        edges: Vec<NewEdge>,
    ) -> Result<Vec<JobId>, PgJobQueueError> {
        let (key, standing) = unleased_in(tx, job).await?;
        if standing.blocked {
            return Err(refused(JobRefusal::Blocked(job.clone())));
        }
        let successors = insert_in(tx, uncharged(jobs), edges).await?;
        delete_in(tx, &[key]).await?;
        Ok(successors)
    }

    /// Releases the lease of `fence` and keeps its job open, with its attempts, last executor,
    /// assigned runner, payload and `rerun`, and logs the attempt as suspended with `usage`. It
    /// writes no edge: whoever opens the interaction the job waits for writes it, and a job that
    /// nothing blocks is ready at once. Refuses a stale fence.
    pub(crate) async fn suspend_in(
        tx: &LockedTx,
        fence: &Fence,
        usage: &Value,
    ) -> Result<SuspendedJob, PgJobQueueError> {
        let Some(job) = fenced_in(tx, fence).await? else {
            return Err(refused(JobRefusal::Stale));
        };
        let row = tx.query_one(sql::SUSPEND, &[&job.key]).await?;
        log_ended_in(tx, &job, fence, LoggedOutcome::Suspended, usage).await?;
        Ok(SuspendedJob {
            job: job_id(job.key),
            waiting: get(&row, 0)?,
        })
    }

    /// Re-opens a job kept without a lease, with no backoff left; its edges stay. Refuses a job
    /// that is gone, leased, cancelled or never retried.
    pub(crate) async fn reopen_in(
        tx: &LockedTx,
        job: &JobId,
        attempts: Attempts,
    ) -> Result<(), PgJobQueueError> {
        let (key, standing) = unleased_in(tx, job).await?;
        if standing.refused {
            return Err(refused(JobRefusal::NeverRetry(job.clone())));
        }
        tx.execute(sql::REOPEN, &[&key, &(attempts == Attempts::Reset)])
            .await?;
        Ok(())
    }

    /// Inserts `jobs`, each with its starting attempts, and `edges`, as
    /// [`JobQueue::insert`](mintswarm_proto::job::queue::JobQueue::insert) does, and gives the
    /// new jobs' ids.
    pub(crate) async fn insert_in(
        tx: &LockedTx,
        jobs: Vec<ChargedJob>,
        edges: Vec<NewEdge>,
    ) -> Result<Vec<JobId>, PgJobQueueError> {
        insert_in(tx, jobs, edges).await
    }

    /// Adds `edge`, as [`JobQueue::link`](mintswarm_proto::job::queue::JobQueue::link) does.
    pub(crate) async fn link_in(tx: &LockedTx, edge: &Edge) -> Result<(), PgJobQueueError> {
        let blocked = job_key(&edge.blocked)?;
        let blocker = job_key(&edge.blocker)?;
        link_in(tx, blocked, blocker, edge.reason).await
    }

    /// Replaces the whole payload of `job`, whatever its status, a leased one included. Refuses
    /// a job that is gone.
    pub(crate) async fn replace_payload_in(
        tx: &LockedTx,
        job: &JobId,
        payload: &Value,
    ) -> Result<(), PgJobQueueError> {
        let gone = || refused(JobRefusal::Gone(job.clone()));
        let key = job_key(job).map_err(|_| gone())?;
        let replaced = tx
            .execute(sql::REPLACE_PAYLOAD, &[&key, &json_text(payload)])
            .await?;
        if replaced == 0 {
            return Err(gone());
        }
        Ok(())
    }

    /// Deletes `jobs`, and with them the `capacity` interactions that block them, as
    /// [`JobQueue::delete`](mintswarm_proto::job::queue::JobQueue::delete) does. An absent job
    /// is ignored. When one of them is leased, it refuses before it deletes any.
    ///
    /// A work item left with no job goes too, with its pins and pause flag, so the caller first
    /// inserts whatever is to stay in it. A job inserted afterwards gets a new work item, which
    /// the continued grants of a job ended before do not match.
    pub(crate) async fn delete_unleased_in(
        tx: &LockedTx,
        jobs: &[JobId],
    ) -> Result<(), PgJobQueueError> {
        let mut keys = jobs.iter().map(job_key).collect::<Result<Vec<_>, _>>()?;
        let standings = standings_in(tx, &keys).await?;
        let leased = keys.iter().find(|key| {
            standings
                .get(key)
                .is_some_and(|standing| standing.status == JobStatus::Leased)
        });
        if let Some(&key) = leased {
            return Err(refused(JobRefusal::Leased(job_id(key))));
        }
        for row in tx.query(sql::CAPACITY_BLOCKERS, &[&keys]).await? {
            keys.push(get(&row, 0)?);
        }
        delete_in(tx, &keys).await?;
        Ok(())
    }

    /// The live jobs of the work item of `project` and `issue` with their edges; none when there
    /// is no such work item.
    pub(crate) async fn item_jobs_in(
        tx: &LockedTx,
        project: &ProjectId,
        issue: &IssueNumber,
    ) -> Result<ItemJobs, PgJobQueueError> {
        let issue = to_bigint(issue.0, "issue")?;
        let jobs = tx
            .query(sql::ITEM_JOBS, &[&project.0, &issue])
            .await?
            .iter()
            .map(rows::job)
            .collect::<Result<Vec<_>, _>>()?;
        let edges = tx
            .query(sql::ITEM_EDGES, &[&project.0, &issue])
            .await?
            .iter()
            .map(|row| {
                Ok(Edge {
                    blocked: job_id(get(row, 0)?),
                    blocker: job_id(get(row, 1)?),
                    reason: rows::block_reason(&get::<String>(row, 2)?)?,
                })
            })
            .collect::<Result<Vec<_>, PgJobQueueError>>()?;
        let newest = |kind| {
            jobs.iter()
                .rfind(|job: &&Job| job.kind == Kind::Job(kind))
                .map(|job| job.id.clone())
        };
        Ok(ItemJobs {
            prepare: newest(JobKind::Prepare),
            release: newest(JobKind::Release),
            jobs,
            edges,
        })
    }
}
