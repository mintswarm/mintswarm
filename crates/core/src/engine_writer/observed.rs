//! The engine's side of the reviews that end an `approve_pr` call
//! (`docs/architecture/approvals.md`, "Reviews that end an approve_pr call").
//!
//! An `approve_pr` call is a human call whose action's `who` names the tracker action
//! `approve_pr` and that declares `approves`, and whose bound input of kind `candidate` names the
//! pull request. `review_cap` names the same tracker action but declares no `approves`, so it is
//! never one.
//!
//! - The writer is `reconcile_pull`'s [`ReviewedCalls`]: [`ReviewedCalls::open_call`] finds the
//!   answerable `approve_pr` call of a work item for a pull request number, in a locked
//!   transaction that ends quietly, and [`ReviewedCalls::answer`] ends it through
//!   [`EngineWriter::answer`] with the ending `observed`, by the review's author through the
//!   client `tracker`.
//! - `plan_observed_in` runs in every write of a plan, once it is applied: for each `approve_pr`
//!   call the write made answerable, by freeing its last `before` hook or by opening it with
//!   none, it coalesces one `reconcile_pull` for each pull row linked to the item with the
//!   candidate's number, so a review given while the call was blocked is found.

use mintswarm_domain::engine::{BoundInput, FrameRef, Plan};
use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId};
use mintswarm_domain::interaction::{Answerer, InteractionEnding};
use mintswarm_domain::item_dag::ItemKey;
use mintswarm_domain::ownership::Client;
use mintswarm_domain::pipeline::load::CompiledProgram;
use mintswarm_domain::pipeline::{ActionImpl, ParamValue};
use mintswarm_domain::{ArtefactKind, CandidateData};
use mintswarm_proto::frontmatter::DataFrontmatter;
use mintswarm_proto::job::interaction::Answered;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::Job;
use mintswarm_proto::job::v1::InteractionKind;
use mintswarm_rules::frontmatter::read_data_document;

use super::answer::GivenAnswer;
use super::convert::{CallPayload, frame_id};
use super::load::Loaded;
use super::resolve::{data_kind, placed};
use super::{EngineWriter, WriterError, Written};
use crate::blob::BlobStore;
use crate::executor::reconcile::observed::{Boxed, OpenCall, ReviewAnswer, ReviewedCalls};
use crate::executor::reconcile::pull::reconcile_pull_job;
use crate::item_dag::postgres::PgTrackedItems;
use crate::queue::{LockedTx, PgJobQueue};
use crate::runs;

/// The tracker action an `approve_pr` call's `who` names.
const APPROVE_PR: &str = "approve_pr";

impl<B: BlobStore> ReviewedCalls for EngineWriter<B> {
    fn open_call<'a>(&'a self, item: &'a ItemKey, number: PrNumber) -> Boxed<'a, Option<OpenCall>> {
        Box::pin(async move {
            let tx = self.queue.begin_locked().await?;
            match self
                .open_call_in(&tx, item.project(), item.issue(), number)
                .await
            {
                Ok(call) => {
                    tx.commit_quiet().await?;
                    Ok(call)
                }
                Err(error) => Ok(tx.finish(Err(error)).await?),
            }
        })
    }

    fn answer(&self, answer: ReviewAnswer) -> Boxed<'_, String> {
        Box::pin(async move {
            let outcome = answer.outcome;
            let given = GivenAnswer {
                interaction: answer.interaction,
                outcome: outcome.to_owned(),
                text: answer.text,
                review_url: Some(answer.review_url),
                subject_sha256: None,
                answerer: Answerer::Login {
                    login: answer.login,
                    client: Client::Tracker,
                },
                ending: InteractionEnding::Observed,
            };
            let written = EngineWriter::answer(self, given).await?;
            Ok(match written {
                Written::Committed { .. } => outcome.to_owned(),
                Written::Refused(refusal) => refusal.name().unwrap_or("NOT_FOUND").to_owned(),
                Written::NoActiveRun => "no_active_run".to_owned(),
                Written::Closing => "closing".to_owned(),
                Written::OutputFailed(_) => "output_failed".to_owned(),
            })
        })
    }
}

impl<B: BlobStore> EngineWriter<B> {
    /// [`ReviewedCalls::open_call`] in `tx`.
    async fn open_call_in(
        &self,
        tx: &LockedTx,
        project: &ProjectId,
        issue: &IssueNumber,
        number: PrNumber,
    ) -> Result<Option<OpenCall>, WriterError> {
        let Some(active) = self.active_in(tx, project, issue).await? else {
            return Ok(None);
        };
        let mut jobs: Vec<&Job> = active.loaded.jobs.values().collect();
        jobs.sort_by(|a, b| a.id.0.cmp(&b.id.0));
        for job in jobs {
            let Some(payload) = human_call(job, &active.loaded)? else {
                continue;
            };
            let frame = FrameRef::Stored(payload.frame.clone());
            let Some(candidate) = self
                .approve_pr_candidate(
                    &active.program,
                    &active.loaded,
                    &Plan::default(),
                    &frame,
                    &payload,
                )
                .await?
            else {
                continue;
            };
            if candidate.pr.get() != number.0 {
                continue;
            }
            let Some(record) = PgJobQueue::interaction_of_job_in(tx, &job.id).await? else {
                continue;
            };
            if let Answered::Accepted(record) = PgJobQueue::answerable_in(tx, &record.id).await? {
                return Ok(Some(OpenCall {
                    interaction: record.id,
                    opened_at: record.opened_at,
                    candidate,
                }));
            }
        }
        Ok(None)
    }

    /// The candidate of the human call `payload` placed at `frame`, when its action is an
    /// `approve_pr` call's; `None` otherwise.
    async fn approve_pr_candidate(
        &self,
        program: &CompiledProgram,
        loaded: &Loaded,
        plan: &Plan,
        frame: &FrameRef,
        payload: &CallPayload,
    ) -> Result<Option<CandidateData>, WriterError> {
        let call = placed(program, &loaded.state, plan, frame, &payload.place)?;
        let Some(action) = &call.occurrence.action else {
            return Ok(None);
        };
        let ActionImpl::Human { who, approves, .. } = &action.impl_ else {
            return Ok(None);
        };
        let names_approve_pr = matches!(
            &who.action,
            ParamValue::Value(name) if name == APPROVE_PR
        );
        if !names_approve_pr || approves.is_empty() {
            return Ok(None);
        }
        for input in payload.bindings.inputs.values() {
            let BoundInput::Revision(bound) = input else {
                continue;
            };
            let Some((data @ ArtefactKind::Candidate, form)) = data_kind(program, &bound.kind)
            else {
                continue;
            };
            let bytes = self
                .blobs
                .get(&bound.sha256.0)
                .await
                .map_err(|error| WriterError::Blobs(error.to_string()))?
                .ok_or_else(|| {
                    WriterError::Document(format!("no blob is stored under {}", bound.sha256.0))
                })?;
            let text = String::from_utf8(bytes).map_err(|_| {
                WriterError::Document(format!("the blob {} is not UTF-8", bound.sha256.0))
            })?;
            return match read_data_document(data, form, &text) {
                Ok(DataFrontmatter::Candidate(candidate)) => Ok(Some(candidate)),
                Ok(_) | Err(_) => Err(WriterError::Document(format!(
                    "the blob {} does not read as a candidate",
                    bound.sha256.0
                ))),
            };
        }
        Ok(None)
    }

    /// Coalesces a `reconcile_pull` for each pull row linked to the work item of `project` and
    /// `issue` with the candidate's number of each `approve_pr` call that `tx` made answerable:
    /// freed of its last blocker, or opened with none. The `loaded` run's `plan` was applied in
    /// `tx`, entering the stored frames `entered` in its order.
    pub(super) async fn plan_observed_in(
        &self,
        tx: &LockedTx,
        (project, issue): (&ProjectId, &IssueNumber),
        program: &CompiledProgram,
        loaded: &Loaded,
        plan: &Plan,
        entered: &[runs::FrameId],
    ) -> Result<(), WriterError> {
        let (freed, opened) = tx.answerable_now().await?;
        if freed.is_empty() && opened.is_empty() {
            return Ok(());
        }
        let mut candidates = Vec::new();
        for job in &freed {
            let Some(stored) = loaded.jobs.get(job) else {
                continue;
            };
            let Some(payload) = human_call(stored, loaded)? else {
                continue;
            };
            let frame = FrameRef::Stored(payload.frame.clone());
            candidates.extend(
                self.approve_pr_candidate(program, loaded, &Plan::default(), &frame, &payload)
                    .await?,
            );
        }
        if !opened.is_empty() {
            let item = PgJobQueue::item_jobs_in(tx, project, issue).await?;
            for job in &opened {
                let Some(stored) = item.jobs.iter().find(|stored| stored.id == *job) else {
                    continue;
                };
                let Some(payload) = human_call(stored, loaded)? else {
                    continue;
                };
                let frame = entered
                    .iter()
                    .position(|id| frame_id(*id) == payload.frame)
                    .map_or_else(|| FrameRef::Stored(payload.frame.clone()), FrameRef::New);
                candidates.extend(
                    self.approve_pr_candidate(program, loaded, plan, &frame, &payload)
                        .await?,
                );
            }
        }
        let items = PgTrackedItems::new(tx);
        for candidate in candidates {
            let number = PrNumber(candidate.pr.get());
            let keys = items.linked_pulls(project, issue, number).await?;
            for key in keys {
                PgJobQueue::coalesce_in(tx, reconcile_pull_job(&key, 0)).await?;
            }
        }
        Ok(())
    }
}

/// The payload of `job` when it is a human call of the `loaded` run; `None` otherwise.
fn human_call(job: &Job, loaded: &Loaded) -> Result<Option<CallPayload>, WriterError> {
    if job.kind != Kind::Interaction(InteractionKind::HumanCall) {
        return Ok(None);
    }
    let payload = CallPayload::from_value(&job.payload)?;
    Ok((payload.run == loaded.state.run).then_some(payload))
}
