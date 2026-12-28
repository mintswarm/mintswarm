//! A runner's permission requests and policy blob downloads (#630 design §8 and §10).
//!
//! - **A permission request** is answered at once when an item rule made since the attempt's
//!   lease was granted settles it, since the assignment's rules could not hold that rule. Rules
//!   made before the grant came with the assignment, so a request they settle, like any other,
//!   gets the interaction open for its job and request id, or a new one that blocks the asking
//!   job.
//! - **A policy blob** is served only under the job's current fence of the asking runner, and
//!   only the policy the job's item pinned.
//!
//! Both lock the runner's row `FOR SHARE` after the queue's lock and before any read, in the
//! order a take does, so a revocation that commits during the call stops it.

use std::time::SystemTime;

use mintswarm_domain::ids::{AttemptId, Fence, JobId, LeaseEpoch, RunnerId};
use mintswarm_domain::interaction::AskKind;
use mintswarm_proto::job::assignment::work_from_payload;
use mintswarm_proto::job::interaction::{NewAsk, NewInteraction, RecordedJob};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{EdgeEnd, NewEdge, NewJob, NewJobScope, NewWorkItem};
use mintswarm_proto::job::v1::{
    BlockReason, Executor, InteractionKind, PermissionAcknowledgement, PermissionJobOpened,
    PermissionRequest, permission_acknowledgement,
};
use mintswarm_proto::runner::v1::assignment::Work;
use mintswarm_proto::runner::v1::{BlobPurpose, GetBlobHeader, GetBlobRequest};
use mintswarm_proto::serde_naming;
use serde_json::json;
use std::time::Duration;
use uuid::Uuid;

use super::{RunnerLink, RunnerLinkError};
use crate::permissions::{
    self, ItemRulesError, StoredRule, convert, item_key, item_trace, settling_row,
};
use crate::queue::{
    ChargedJob, HeldJob, LockedTx, PgJobQueue, PgJobQueueError, TxError, TxFailure,
};

/// The media type of a policy blob.
pub const POLICY_MEDIA_TYPE: &str = "application/json";

/// Why a permission request was refused; nothing was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PermissionRefusal {
    /// The fence is not current, or another holder has it.
    Stale,
    /// The request names another job than the fence's.
    WrongJob,
    /// The request's agent is not the job's stage, or the job is no stage job.
    WrongAgent,
    /// The request does not read; why.
    Unreadable(String),
    /// The job's item has no pinned policy.
    NoPolicy,
}

/// What became of a permission request.
#[derive(Clone, Debug, PartialEq)]
pub enum PermissionReply {
    /// The acknowledgement for the runner: an answer, or the interaction that holds the request.
    Acknowledged(PermissionAcknowledgement),
    /// The request was refused.
    Refused(PermissionRefusal),
}

/// Why a policy blob download was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlobGetRefusal {
    /// The purpose is not `BLOB_PURPOSE_POLICY`.
    Purpose,
    /// The fence is not current, or another holder has it.
    Stale,
    /// The sha256 is not the policy the job's item pinned.
    NotPinned,
}

/// What a policy blob download got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlobGot {
    /// The blob's header and bytes.
    Served {
        /// The header: the sha256, the size and the media type.
        header: GetBlobHeader,
        /// The bytes.
        bytes: Vec<u8>,
    },
    /// The download was refused.
    Refused(BlobGetRefusal),
}

impl From<ItemRulesError> for RunnerLinkError {
    fn from(error: ItemRulesError) -> Self {
        match error {
            ItemRulesError::Queue(error) => Self::Queue(error),
            ItemRulesError::OutOfRange(reason) => Self::Queue(PgJobQueueError::OutOfRange(reason)),
        }
    }
}

impl From<TxError> for RunnerLinkError {
    fn from(error: TxError) -> Self {
        Self::Queue(error.into())
    }
}

impl TxFailure for RunnerLinkError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Queue(error) => error.keeps_session(),
            _ => true,
        }
    }
}

/// Locks `runner`'s row `FOR SHARE` in `tx`: [`RunnerLinkError::UnknownRunner`] or
/// [`RunnerLinkError::Revoked`] unless it is registered and not revoked.
pub(super) async fn share_runner(tx: &LockedTx, runner: &RunnerId) -> Result<(), RunnerLinkError> {
    match PgJobQueue::share_runner_in(tx, runner).await? {
        None => Err(RunnerLinkError::UnknownRunner(runner.clone())),
        Some(true) => Err(RunnerLinkError::Revoked(runner.clone())),
        Some(false) => Ok(()),
    }
}

impl RunnerLink {
    /// Answers `runner`'s permission `request`: at once when an item rule made since the
    /// attempt's lease was granted settles it, else with the interaction open for its job and
    /// request id, else with a new permission interaction that blocks the asking job, all in one
    /// locked transaction. [`RunnerLinkError::UnknownRunner`] or [`RunnerLinkError::Revoked`]
    /// with nothing written.
    pub async fn permission_request(
        &self,
        runner: &RunnerId,
        request: &PermissionRequest,
    ) -> Result<PermissionReply, RunnerLinkError> {
        self.admitted(runner).await?;
        let tx = self.queue.begin_locked().await?;
        let result = request_in(&tx, runner, request).await;
        match result {
            Ok(PermissionReply::Refused(refusal)) => {
                tx.rollback().await.map_err(PgJobQueueError::from)?;
                Ok(PermissionReply::Refused(refusal))
            }
            result => tx.finish(result).await,
        }
    }

    /// Serves `runner` the policy blob `request` names: only for `BLOB_PURPOSE_POLICY`, only
    /// under the job's current fence held by `runner`, and only the policy its item pinned.
    /// Writes nothing. [`RunnerLinkError::UnknownRunner`] or [`RunnerLinkError::Revoked`]
    /// before anything is read.
    pub async fn get_blob(
        &self,
        runner: &RunnerId,
        request: &GetBlobRequest,
    ) -> Result<BlobGot, RunnerLinkError> {
        self.admitted(runner).await?;
        if request.purpose() != BlobPurpose::Policy {
            return Ok(BlobGot::Refused(BlobGetRefusal::Purpose));
        }
        let tx = self.queue.begin_locked().await?;
        let result = blob_in(&tx, runner, request).await;
        tx.finish(result).await
    }

    /// The pinned policy's sha256 of the item of a stage job and the unrevoked rules of its
    /// stage agent, for its assignment; `None` when the job has no item or the item no pinned
    /// policy.
    pub(super) async fn stage_policy(
        &self,
        scope: &mintswarm_proto::job::queue::JobScope,
        agent: &str,
    ) -> Result<Option<(String, Vec<mintswarm_proto::job::v1::ItemRule>)>, RunnerLinkError> {
        let mintswarm_proto::job::queue::JobScope::Item(item) = scope else {
            return Ok(None);
        };
        let rules = self.item_rules.assignment(item, agent).await?;
        Ok(rules.map(|(sha256, rules)| (sha256, rules.iter().map(convert::wire_rule).collect())))
    }
}

/// The fence a request names.
pub(super) fn fence_of(attempt: &str, epoch: u64) -> Fence {
    Fence {
        attempt: AttemptId(attempt.to_owned()),
        lease_epoch: LeaseEpoch(epoch),
    }
}

async fn request_in(
    tx: &LockedTx,
    runner: &RunnerId,
    request: &PermissionRequest,
) -> Result<PermissionReply, RunnerLinkError> {
    let refused = |refusal| Ok(PermissionReply::Refused(refusal));
    share_runner(tx, runner).await?;
    let fence = fence_of(&request.attempt_id, request.lease_epoch);
    let Some(held) = PgJobQueue::held_by_in(tx, &fence, runner).await? else {
        return refused(PermissionRefusal::Stale);
    };
    if held.job.id.0 != request.job_id {
        return refused(PermissionRefusal::WrongJob);
    }
    match work_from_payload(&held.job, &fence) {
        Ok(Work::Stage(stage)) if stage.stage == request.agent => {}
        _ => return refused(PermissionRefusal::WrongAgent),
    }
    let asked = match convert::asked_command(request) {
        Ok(asked) => asked,
        Err(reason) => return refused(PermissionRefusal::Unreadable(reason)),
    };
    let Ok(request_id) = Uuid::parse_str(&request.request_id) else {
        return refused(PermissionRefusal::Unreadable(
            "the request id is not a UUID".to_owned(),
        ));
    };
    let client = tx.client();
    let key = item_key(&held.item)?;
    let Some(policy) = permissions::policy_in(client, key).await? else {
        return refused(PermissionRefusal::NoPolicy);
    };
    let stored = permissions::rules_in(client, key, &request.agent).await?;
    if let Some(answer) = settled_since(&policy, request, &asked, &stored, held.granted_at) {
        return Ok(acknowledged(request, answer));
    }
    let job = held.job.id.clone();
    let job_key: i64 = job
        .0
        .parse()
        .map_err(|_| PgJobQueueError::OutOfRange(format!("job {}", job.0)))?;
    if let Some(open) = permissions::open_of_request_in(client, job_key, request_id).await? {
        return Ok(opened(request, open.0));
    }
    let offers = match policy.agent(&request.agent) {
        Some(agent) => mintswarm_domain::permissions::offers(&asked, agent),
        None => return refused(PermissionRefusal::NoPolicy),
    };
    let record = new_interaction(
        &held,
        request,
        &offers,
        permissions::item_kind_in(client, key).await?,
    )?;
    let ids = PgJobQueue::insert_in(
        tx,
        vec![ChargedJob::from(record)],
        vec![NewEdge {
            blocked: EdgeEnd::Job(job),
            blocker: EdgeEnd::New(0),
            reason: BlockReason::Interaction,
        }],
    )
    .await?;
    let interaction = PgJobQueue::interaction_of_job_in(tx, &ids[0])
        .await?
        .ok_or_else(|| PgJobQueueError::OutOfRange("a permission job has no record".to_owned()))?;
    Ok(opened(request, interaction.id.0))
}

/// The answer of the item rule that settles `asked` when its row was made after `granted_at`.
fn settled_since(
    policy: &mintswarm_domain::permissions::Policy,
    request: &PermissionRequest,
    asked: &mintswarm_domain::permissions::AskedCommand,
    stored: &[StoredRule],
    granted_at: SystemTime,
) -> Option<mintswarm_proto::job::v1::PermissionAnswer> {
    let domain: Vec<_> = stored.iter().map(|stored| stored.rule.clone()).collect();
    let decision = policy.decide_shell(&request.agent, &asked.shell_use(), &domain);
    let rule = item_trace(&decision)?;
    let row = settling_row(stored, rule)?;
    (row.created_at > granted_at).then(|| convert::wire_answer(&row.rule))
}

fn acknowledged(
    request: &PermissionRequest,
    answer: mintswarm_proto::job::v1::PermissionAnswer,
) -> PermissionReply {
    PermissionReply::Acknowledged(PermissionAcknowledgement {
        request_id: request.request_id.clone(),
        result: Some(permission_acknowledgement::Result::Answer(answer)),
    })
}

fn opened(request: &PermissionRequest, interaction_id: String) -> PermissionReply {
    PermissionReply::Acknowledged(PermissionAcknowledgement {
        request_id: request.request_id.clone(),
        result: Some(permission_acknowledgement::Result::JobOpened(
            PermissionJobOpened { interaction_id },
        )),
    })
}

/// The permission job of `request` from `held`, with its record: the ask holds the request, the
/// subject the offers and the runner's trace.
fn new_interaction(
    held: &HeldJob,
    request: &PermissionRequest,
    offers: &mintswarm_domain::permissions::Offers,
    kind: mintswarm_proto::job::v1::WorkItemKind,
) -> Result<RecordedJob, RunnerLinkError> {
    let stored = serde_naming::to_value(request)
        .map_err(|error| PgJobQueueError::OutOfRange(format!("the request: {error}")))?;
    let job = NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: held.project.clone(),
            issue: held.issue.clone(),
            kind,
            parent: None,
        }),
        kind: Kind::Interaction(InteractionKind::Permission),
        executor: Executor::Interactive,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    };
    Ok(RecordedJob {
        job,
        record: Some(NewInteraction {
            ask: Some(NewAsk {
                kind: AskKind::Permission,
                job: JobId(held.job.id.0.clone()),
                attempt: AttemptId(request.attempt_id.clone()),
                request_id: request.request_id.clone(),
                agent: request.agent.clone(),
                request: stored,
            }),
            subject: convert::subject_json(offers, &request.trace),
            ..NewInteraction::default()
        }),
    })
}

/// The policy blob `request` names, under its fence held by `runner`.
async fn blob_in(
    tx: &LockedTx,
    runner: &RunnerId,
    request: &GetBlobRequest,
) -> Result<BlobGot, RunnerLinkError> {
    share_runner(tx, runner).await?;
    let fence = fence_of(&request.attempt_id, request.lease_epoch);
    let Some(held) = PgJobQueue::held_by_in(tx, &fence, runner).await? else {
        return Ok(BlobGot::Refused(BlobGetRefusal::Stale));
    };
    let client = tx.client();
    let key = item_key(&held.item)?;
    let pinned = permissions::pinned_policy_in(client, key).await?;
    if pinned.as_deref() != Some(request.sha256.as_str()) {
        return Ok(BlobGot::Refused(BlobGetRefusal::NotPinned));
    }
    let bytes = permissions::blob_in(client, &request.sha256)
        .await?
        .ok_or_else(|| {
            PgJobQueueError::OutOfRange(format!("policy blob {} is missing", request.sha256))
        })?;
    Ok(BlobGot::Served {
        header: GetBlobHeader {
            sha256: request.sha256.clone(),
            size: bytes.len() as u64,
            media_type: POLICY_MEDIA_TYPE.to_owned(),
        },
        bytes,
    })
}
