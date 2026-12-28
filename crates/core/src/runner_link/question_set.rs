//! A runner's question-set requests (#926 design §6.1 and §6.2).
//!
//! The link checks the request's fence, its job and its agent, and the queue's
//! [`PgJobQueue::open_question_set_in`] does the rest in the same locked transaction: the replay,
//! the question rules and the interactions it opens. It locks the runner's row `FOR SHARE` after
//! the queue's lock and before any read, in the order a take does, so a revocation that commits
//! during the call stops it.

use mintswarm_domain::ids::{AttemptId, JobId, RunnerId};
use mintswarm_proto::job::assignment::work_from_payload;
use mintswarm_proto::job::queue::NewWorkItem;
use mintswarm_proto::runner::v1::assignment::Work;
use mintswarm_proto::runner::v1::{
    QuestionSetAcknowledgement, QuestionSetRefusal, QuestionSetRequest,
    question_set_acknowledgement,
};
use uuid::Uuid;

use super::permission::{fence_of, share_runner};
use super::{RunnerLink, RunnerLinkError};
use crate::permissions::{self, item_key};
use crate::queue::{LockedTx, PgJobQueue, SetAsker, SetResult, question_set_refused};

impl RunnerLink {
    /// Answers `runner`'s question-set `request` in one locked transaction: `STALE_FENCE` when
    /// `runner` does not hold the fence the request carries, or the request names another job,
    /// an agent other than the job's stage or a request id that is not a UUID; otherwise what
    /// [`PgJobQueue::open_question_set_in`] gives. A refusal rolls back, so it writes nothing.
    /// [`RunnerLinkError::UnknownRunner`] or [`RunnerLinkError::Revoked`] with nothing written.
    pub async fn question_set_request(
        &self,
        runner: &RunnerId,
        request: &QuestionSetRequest,
    ) -> Result<QuestionSetAcknowledgement, RunnerLinkError> {
        self.admitted(runner).await?;
        let tx = self.queue.begin_locked().await?;
        let result = request_in(&tx, runner, request).await;
        let acknowledged = |result| QuestionSetAcknowledgement {
            request_id: request.request_id.clone(),
            result: Some(result),
        };
        match result {
            Ok(refused @ question_set_acknowledgement::Result::Refused(_)) => {
                tx.rollback()
                    .await
                    .map_err(crate::queue::PgJobQueueError::from)?;
                Ok(acknowledged(refused))
            }
            result => tx.finish(result).await.map(acknowledged),
        }
    }
}

async fn request_in(
    tx: &LockedTx,
    runner: &RunnerId,
    request: &QuestionSetRequest,
) -> Result<SetResult, RunnerLinkError> {
    let stale = || {
        Ok(question_set_refused(
            QuestionSetRefusal::StaleFence,
            Vec::new(),
        ))
    };
    share_runner(tx, runner).await?;
    let fence = fence_of(&request.attempt_id, request.lease_epoch);
    let Some(held) = PgJobQueue::held_by_in(tx, &fence, runner).await? else {
        return stale();
    };
    if held.job.id.0 != request.job_id {
        return stale();
    }
    match work_from_payload(&held.job, &fence) {
        Ok(Work::Stage(stage)) if stage.stage == request.agent => {}
        _ => return stale(),
    }
    let Ok(request_id) = Uuid::parse_str(&request.request_id) else {
        return stale();
    };
    let kind = permissions::item_kind_in(tx.client(), item_key(&held.item)?).await?;
    let asker = SetAsker {
        job: JobId(held.job.id.0.clone()),
        item: NewWorkItem {
            project: held.project.clone(),
            issue: held.issue.clone(),
            kind,
            parent: None,
        },
        attempt: AttemptId(request.attempt_id.clone()),
        request_id,
        agent: request.agent.clone(),
    };
    Ok(PgJobQueue::open_question_set_in(tx, &asker, &request.questions).await?)
}
