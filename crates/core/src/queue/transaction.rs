//! The operations on jobs that a caller composes in one [`LockedTx`] with writes of its own,
//! beside [`PgJobQueue::end_leased_in`] and [`PgJobQueue::continue_in`]: ending, suspending and
//! re-opening a job, saving its checkpoint, ending and answering an interaction, inserting,
//! linking, replacing a payload and deleting, and the reads of a work item's jobs and of an
//! escalation.
//!
//! Each refuses with an error, except [`PgJobQueue::answer_in`]. A job or fence in the wrong
//! state is a [`JobRefusal`], found before the operation's own first write; an insert's or a
//! link's own error may come after one. The operation cannot undo what was written, so the caller
//! passes every error to [`LockedTx::finish`], which rolls the whole transaction back.
//! `answer_in` gives its refusal as a value, [`Answered::Refused`], found before its first write
//! too, and the caller rolls back on that itself.

use std::collections::HashMap;

use mintswarm_domain::engine::DeletionReason;
use std::time::SystemTime;

use mintswarm_domain::ids::Fence;
use mintswarm_domain::ids::{
    AttemptId, InteractionId, IssueNumber, JobId, ProjectId, RunId, RunnerId, WorkItemId,
};
use mintswarm_domain::interaction::{
    AnswerRefusal, EndingRule, Extent, FoundInteraction, InteractionEnding, RecordedEnding,
    answerable,
};
use mintswarm_proto::job::interaction::{Answer, Answered, EndedInteraction, RecordedJob};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::planner::EscalationPayload;
use mintswarm_proto::job::queue::{
    CheckpointRef, Edge, Holder, Job, JobScope, LoggedOutcome, NewEdge, SuspendedJob,
};
use mintswarm_proto::job::v1::{JobKind, JobStatus};
use serde_json::Value;
use uuid::Uuid;

use super::interactions::{Named, check_reason, delete_in, write_outcome_in};
use super::locked::LockedTx;
use super::postgres::{
    ChargedJob, JobRefusal, PgJobQueue, PgJobQueueError, fenced_in, insert_in, job_ended, link_in,
    log_ended_in, uncharged,
};
use super::rows::{self, get, job_id, job_key, json_text, to_bigint};
use super::{InteractionOutcome, InteractionRecord, sql};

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

/// What [`PgJobQueue::end_interaction_in`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EndedWait {
    /// The successors' ids, in order.
    pub(crate) successors: Vec<JobId>,
    /// The interactions that blocked the ended one and went with it, as withdrawn.
    pub(crate) withdrawn: Vec<EndedInteraction>,
}

/// What an accepted [`PgJobQueue::answer_in`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AnsweredWait {
    /// The interaction it ended.
    pub(crate) ended: EndedInteraction,
    /// The successors' ids, in order.
    pub(crate) successors: Vec<JobId>,
    /// The interactions that blocked the ended one and went with it, as withdrawn.
    pub(crate) withdrawn: Vec<EndedInteraction>,
}

/// A leased job of a work item, as [`PgJobQueue::held_by_in`] reads it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HeldJob {
    /// The job, with its payload and lease.
    pub(crate) job: Job,
    /// Its work item.
    pub(crate) item: WorkItemId,
    /// The work item's project.
    pub(crate) project: ProjectId,
    /// The work item's number.
    pub(crate) issue: IssueNumber,
    /// When the current lease was granted: the attempt's assignment.
    pub(crate) granted_at: SystemTime,
}

/// What decides whether an operation takes a job.
struct Standing {
    status: JobStatus,
    refused: bool,
    blocked: bool,
    kind: Kind,
    interaction: Option<Uuid>,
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
                kind: rows::kind(&get::<String>(row, 4)?)?,
                interaction: get(row, 5)?,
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

/// What an answer finds of the interaction of `record`.
async fn found_in(
    tx: &LockedTx,
    record: &InteractionRecord,
) -> Result<FoundInteraction, PgJobQueueError> {
    if let Some((at, outcome)) = &record.ended {
        return Ok(FoundInteraction::Ended(RecordedEnding {
            ending: outcome.ending,
            at: *at,
            reason: outcome.reason.clone(),
            identity: outcome.identity.clone(),
            login: outcome.login.clone(),
            client: outcome.client,
        }));
    }
    let key = job_key(&record.job)?;
    let standing = standings_in(tx, &[key])
        .await?
        .remove(&key)
        .ok_or_else(|| {
            PgJobQueueError::OutOfRange(format!(
                "interaction {} has neither a job nor an outcome",
                record.id.0
            ))
        })?;
    Ok(FoundInteraction::Open {
        held: standing.status == JobStatus::Cancelled,
        blocked: standing.blocked,
    })
}

impl PgJobQueue {
    /// Ends a job that holds no lease, such as an observed external fact or an exhausted job, and
    /// gives the ids of its successors, the `jobs` with their `edges`, which are written before it
    /// goes. No attempt ends, so none is logged. Refuses a job that is gone, leased or cancelled,
    /// an interaction with a record, which [`PgJobQueue::end_interaction_in`] ends, and a job that
    /// is still blocked.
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
        jobs: Vec<RecordedJob>,
        edges: Vec<NewEdge>,
    ) -> Result<Vec<JobId>, PgJobQueueError> {
        let (key, standing) = unleased_in(tx, job).await?;
        if standing.kind.has_record() {
            return Err(refused(JobRefusal::NoEnding(job.clone())));
        }
        if standing.blocked {
            return Err(refused(JobRefusal::Blocked(job.clone())));
        }
        let successors = insert_in(tx, uncharged(jobs), edges).await?;
        delete_in(tx, &[key], &[], Named::ByExtent, Some(&job_ended())).await?;
        Ok(successors)
    }

    /// Ends the interaction of `job` with `outcome`, any ending with what belongs to it, and gives
    /// the ids of its successors, the `jobs` with their `edges`, which are written before it goes.
    /// The interaction is always deleted, an escalation, a `cancelled`, a held and a blocked one
    /// included: refusing an answer to one of these is the caller's. The interactions that block
    /// it are withdrawn, except an escalation and a `cancelled` one, which stay.
    ///
    /// Refuses a job that is gone, one without an interaction record, and a `deadline` or a
    /// `withdrawn` without a reason.
    pub(crate) async fn end_interaction_in(
        tx: &LockedTx,
        job: &JobId,
        outcome: &InteractionOutcome,
        jobs: Vec<RecordedJob>,
        edges: Vec<NewEdge>,
    ) -> Result<EndedWait, PgJobQueueError> {
        let gone = || refused(JobRefusal::Gone(job.clone()));
        let key = job_key(job).map_err(|_| gone())?;
        let standing = standings_in(tx, &[key])
            .await?
            .remove(&key)
            .ok_or_else(gone)?;
        let interaction = standing
            .interaction
            .ok_or_else(|| refused(JobRefusal::NoRecord(job.clone())))?;
        check_reason(outcome.ending, outcome.reason.as_deref())?;
        let successors = insert_in(tx, uncharged(jobs), edges).await?;
        write_outcome_in(tx, key, interaction, outcome).await?;
        // The interaction has its outcome, so the rule ends its blockers alone.
        let blockers = EndingRule {
            ending: DeletionReason::Withdrawn,
            reason: "the interaction it blocked has ended".to_owned(),
            extent: Extent::Run,
        };
        let deleted = delete_in(tx, &[key], &[], Named::Always, Some(&blockers)).await?;
        Ok(EndedWait {
            successors,
            withdrawn: deleted.ended,
        })
    }

    /// Ends `interaction` as a person's `answer`, with the successors `jobs` and their `edges`,
    /// when [`answerable`] lets it. The first answer wins. A text that is not a UUID names no
    /// interaction. The caller gives the `ending`: `answered` for an answer given through a
    /// surface, `observed` for one the plane saw on the tracker, such as a review. Any other
    /// ending is refused with [`JobRefusal::AnswerEnding`] before the first write.
    ///
    /// A refusal is a value, found before the first write, and the caller rolls back on it, as on
    /// a stale [`PgJobQueue::fail_in`].
    ///
    /// It re-opens nothing. The job that an `answer` or a `permission` interaction suspended is
    /// ready once nothing blocks it. The job behind an escalation and the item behind a
    /// `cancelled` interaction stay stopped until the caller re-opens the job, or resumes or drops
    /// the item, in the same transaction.
    pub(crate) async fn answer_in(
        tx: &LockedTx,
        interaction: &InteractionId,
        answer: Answer,
        ending: InteractionEnding,
        jobs: Vec<RecordedJob>,
        edges: Vec<NewEdge>,
    ) -> Result<Answered<AnsweredWait>, PgJobQueueError> {
        if !matches!(
            ending,
            InteractionEnding::Answered | InteractionEnding::Observed
        ) {
            return Err(refused(JobRefusal::AnswerEnding(ending)));
        }
        let record = match Self::answerable_in(tx, interaction).await? {
            Answered::Accepted(record) => record,
            Answered::Refused(refusal) => return Ok(Answered::Refused(refusal)),
        };
        let (identity, login, client) = answer.answerer.into_parts();
        let outcome = InteractionOutcome {
            outcome: answer.outcome,
            answer: answer.answer,
            identity,
            login,
            client: Some(client),
            source_url: answer.source_url,
            ..InteractionOutcome::of(ending)
        };
        let ended = Self::end_interaction_in(tx, &record.job, &outcome, jobs, edges).await?;
        Ok(Answered::Accepted(AnsweredWait {
            ended: EndedInteraction {
                interaction: record.id,
                job: record.job,
                kind: record.kind,
            },
            successors: ended.successors,
            withdrawn: ended.withdrawn,
        }))
    }

    /// The record of `interaction` when [`answerable`] lets a person's answer end it, as
    /// [`PgJobQueue::answer_in`] decides before its first write; the refusal otherwise. It writes
    /// nothing, so a caller can learn the interaction's job and kind before it plans the answer.
    pub(crate) async fn answerable_in(
        tx: &LockedTx,
        interaction: &InteractionId,
    ) -> Result<Answered<InteractionRecord>, PgJobQueueError> {
        let row = match Uuid::parse_str(&interaction.0) {
            Ok(id) => tx.query_opt(sql::INTERACTION_ONE, &[&id]).await?,
            Err(_) => None,
        };
        let record = row.map_or(Ok(None), |row| rows::interaction(&row, 0))?;
        let found = match &record {
            Some(record) => Some(found_in(tx, record).await?),
            None => None,
        };
        Ok(match (record, answerable(found)) {
            (Some(record), Ok(())) => Answered::Accepted(record),
            (_, Err(refusal)) => Answered::Refused(refusal),
            (None, Ok(())) => Answered::Refused(AnswerRefusal::NotFound),
        })
    }

    /// The record of the interaction of `job`, with its outcome; `None` for a job that is gone
    /// or has no record.
    pub(crate) async fn interaction_of_job_in(
        tx: &LockedTx,
        job: &JobId,
    ) -> Result<Option<InteractionRecord>, PgJobQueueError> {
        let Ok(key) = job_key(job) else {
            return Ok(None);
        };
        let row = tx.query_opt(sql::INTERACTION_OF_JOB, &[&key]).await?;
        row.map_or(Ok(None), |row| rows::interaction(&row, 0))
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

    /// The leased job of a work item that `fence` names when `runner` holds its lease; `None`
    /// when the fence is not current, another holder has it, or the job has no work item.
    pub(crate) async fn held_by_in(
        tx: &LockedTx,
        fence: &Fence,
        runner: &RunnerId,
    ) -> Result<Option<HeldJob>, PgJobQueueError> {
        let Ok(epoch) = i64::try_from(fence.lease_epoch.0) else {
            return Ok(None);
        };
        let Some(row) = tx
            .query_opt(sql::FENCED_JOB, &[&fence.attempt.0, &epoch])
            .await?
        else {
            return Ok(None);
        };
        let job = rows::job(&row)?;
        let holds = job
            .lease
            .as_ref()
            .is_some_and(|lease| lease.holder == Holder::Runner(runner.clone()));
        let JobScope::Item(item) = job.scope.clone() else {
            return Ok(None);
        };
        if !holds {
            return Ok(None);
        }
        let granted_at = rows::granted_at(&row)?
            .ok_or_else(|| PgJobQueueError::OutOfRange("a lease has no grant time".to_owned()))?;
        let project: Option<String> = get(&row, rows::JOB_COLUMNS)?;
        let issue: Option<i64> = get(&row, rows::JOB_COLUMNS + 1)?;
        let (Some(project), Some(issue)) = (project, issue) else {
            return Ok(None);
        };
        let issue = u64::try_from(issue)
            .map_err(|_| PgJobQueueError::OutOfRange(format!("issue {issue}")))?;
        Ok(Some(HeldJob {
            job,
            item,
            project: ProjectId(project),
            issue: IssueNumber(issue),
            granted_at,
        }))
    }

    /// Locks the row of `runner` `FOR SHARE`, as a take does, and gives whether it is revoked;
    /// `None` for a runner that is not registered. A revocation therefore commits either before
    /// the caller's transaction reads the row or after it ends.
    pub(crate) async fn share_runner_in(
        tx: &LockedTx,
        runner: &RunnerId,
    ) -> Result<Option<bool>, PgJobQueueError> {
        let row = tx.query_opt(sql::SHARE_RUNNER, &[&runner.0]).await?;
        row.map(|row| get(&row, 0)).transpose()
    }

    /// Keeps `checkpoint` as the one of `job`, left by `attempt`, in place of any earlier one.
    pub(crate) async fn save_checkpoint_in(
        tx: &LockedTx,
        job: &JobId,
        attempt: &AttemptId,
        checkpoint: &CheckpointRef,
    ) -> Result<(), PgJobQueueError> {
        tx.execute(
            sql::SAVE_CHECKPOINT,
            &[
                &job_key(job)?,
                &attempt.0,
                &checkpoint.wip_ref,
                &checkpoint.wip_commit,
            ],
        )
        .await?;
        Ok(())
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

    /// Deletes `jobs`, and with them the interactions that block them, which end by `rule`, as
    /// [`JobQueue::delete`](mintswarm_proto::job::queue::JobQueue::delete) does, and gives the
    /// interactions it ended. An absent job is ignored. When one of `jobs` is leased, it refuses
    /// before it deletes any, as it does when `rule` has no reason.
    ///
    /// A work item left with no job goes too, with its pins and pause flag, so the caller first
    /// inserts whatever is to stay in it. A job inserted afterwards gets a new work item, which
    /// the continued grants of a job ended before do not match.
    pub(crate) async fn delete_unleased_in(
        tx: &LockedTx,
        jobs: &[JobId],
        rule: &EndingRule,
    ) -> Result<Vec<EndedInteraction>, PgJobQueueError> {
        Self::delete_unleased_keeping_in(tx, jobs, &[], rule).await
    }

    /// [`PgJobQueue::delete_unleased_in`], except that the blockers `keep` are never taken with
    /// the jobs they block: each stays open, with no outcome, and loses only its edges into the
    /// deleted jobs. The engine's writer keeps a rewind chain's human call so when it deletes the
    /// job that waits for the rewinds.
    pub(crate) async fn delete_unleased_keeping_in(
        tx: &LockedTx,
        jobs: &[JobId],
        keep: &[JobId],
        rule: &EndingRule,
    ) -> Result<Vec<EndedInteraction>, PgJobQueueError> {
        let keys = jobs.iter().map(job_key).collect::<Result<Vec<_>, _>>()?;
        let keep = keep.iter().map(job_key).collect::<Result<Vec<_>, _>>()?;
        let standings = standings_in(tx, &keys).await?;
        let leased = keys.iter().find(|key| {
            standings
                .get(key)
                .is_some_and(|standing| standing.status == JobStatus::Leased)
        });
        if let Some(&key) = leased {
            return Err(refused(JobRefusal::Leased(job_id(key))));
        }
        let deleted = delete_in(tx, &keys, &keep, Named::ByExtent, Some(rule)).await?;
        Ok(deleted.ended)
    }

    /// The escalation of `job` as the planner reads it, with the cause from its record and the
    /// resume kind from its payload; `None` for a job that is gone or not an escalation, and for
    /// one whose cause or resume kind is missing or not a known name.
    pub(crate) async fn escalation_in(
        tx: &LockedTx,
        job: &JobId,
    ) -> Result<Option<EscalationPayload>, PgJobQueueError> {
        let Ok(key) = job_key(job) else {
            return Ok(None);
        };
        let Some(row) = tx.query_opt(sql::ESCALATION, &[&key]).await? else {
            return Ok(None);
        };
        let subject = rows::json(&get::<String>(&row, 0)?, "subject")?;
        let payload = rows::json(&get::<String>(&row, 1)?, "payload")?;
        Ok(EscalationPayload::from_parts(&subject, &payload))
    }

    /// The run each record of the interaction jobs among `jobs` names, for those that name one.
    /// A job that is gone, or no interaction, or whose record names no run, is left out.
    pub(crate) async fn interaction_runs_in(
        tx: &LockedTx,
        jobs: &[JobId],
    ) -> Result<HashMap<JobId, RunId>, PgJobQueueError> {
        let keys: Vec<i64> = jobs.iter().filter_map(|job| job_key(job).ok()).collect();
        tx.query(sql::INTERACTION_RUNS, &[&keys])
            .await?
            .iter()
            .map(|row| {
                Ok((
                    job_id(get::<i64>(row, 0)?),
                    RunId(get::<Uuid>(row, 1)?.to_string()),
                ))
            })
            .collect()
    }

    /// The subject of the record of the escalation `job`, as stored; `None` for a job that is
    /// gone or not an escalation.
    pub(crate) async fn escalation_subject_in(
        tx: &LockedTx,
        job: &JobId,
    ) -> Result<Option<Value>, PgJobQueueError> {
        let Ok(key) = job_key(job) else {
            return Ok(None);
        };
        let Some(row) = tx.query_opt(sql::ESCALATION, &[&key]).await? else {
            return Ok(None);
        };
        Ok(Some(rows::json(&get::<String>(&row, 0)?, "subject")?))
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
