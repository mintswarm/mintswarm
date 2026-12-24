//! An answer by an outcome: [`EngineWriter::answer_in`] ends a human call or an escalation of the
//! work item's active run by an outcome it offers, in the caller's locked transaction, and
//! [`EngineWriter::answer`] does so in one of its own (`docs/architecture/job-queue.md`, "How an
//! answer ends by an outcome").
//!
//! It reads the interaction's record, refusing what [`interaction::answerable`] refuses, loads the
//! item's active run once, finds a human call's action in the pinned program, and runs the pure
//! [`decide`]. Text that goes to the action's `steer` output becomes a steer document of kind
//! `answer`, put in the blob store under its sha256. The writer's step then writes the outcome
//! row, the end of the job and the step's plan as for any [`Finish::Answer`].
//!
//! A `cancelled` interaction is decided like the others and then gets the writer's answer: it
//! outlives its run, so the writer answers no active run until #812 adds `resume` and `drop` at
//! that arm, in the same transaction.
//!
//! [`interaction::answerable`]: mintswarm_domain::interaction::answerable

use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::engine::{FrameRef, Plan};
use mintswarm_domain::ids::InteractionId;
use mintswarm_domain::interaction::outcome::{Asked, Given, STEER_OUTPUT, decide};
use mintswarm_domain::interaction::{Answerer, InteractionEnding};
use mintswarm_domain::pipeline::Name;
use mintswarm_domain::pipeline::load::Sha256;
use mintswarm_domain::records::SteerVia;
use mintswarm_domain::time::format_rfc3339_utc;
use mintswarm_domain::{SteerData, SteerSource};
use mintswarm_proto::job::interaction::{Answer, Answered};
use mintswarm_proto::job::v1::InteractionKind;
use serde_json::{Value, json};

use super::convert::CallPayload;
use super::resolve::placed;
use super::{Ending, EngineWriter, Finish, WriterError, Written};
use crate::blob::BlobStore;
use crate::queue::{LockedTx, PgJobQueue};

/// A person's answer by an outcome, as a surface gives it.
#[derive(Clone, Debug)]
pub(crate) struct GivenAnswer {
    /// The interaction answered.
    pub(crate) interaction: InteractionId,
    /// The outcome's name.
    pub(crate) outcome: String,
    /// The text; a review's body when `review_url` is set.
    pub(crate) text: Option<String>,
    /// The URL of the review on the tracker that the answer is, if it is one.
    pub(crate) review_url: Option<String>,
    /// The subject digest the person was shown, if the surface gives it.
    pub(crate) subject_sha256: Option<String>,
    /// Who answers, and where.
    pub(crate) answerer: Answerer,
    /// How the interaction ends: `answered` for an answer through a surface, `observed` for one
    /// the plane saw on the tracker.
    pub(crate) ending: InteractionEnding,
}

impl<B: BlobStore> EngineWriter<B> {
    /// Ends the interaction of `given` by its outcome in a locked transaction of its own, as
    /// [`EngineWriter::answer_in`] says: it commits on [`Ending::Commit`] and rolls back
    /// otherwise.
    pub(crate) async fn answer(&self, given: GivenAnswer) -> Result<Written, WriterError> {
        let tx = self.queue.begin_locked().await?;
        match self.answer_in(&tx, given).await {
            Ok(Ending::Commit(written)) => tx.finish(Ok(written)).await,
            Ok(Ending::Rollback(written)) => {
                tx.rollback().await?;
                Ok(written)
            }
            Err(error) => tx.finish(Err(error)).await,
        }
    }

    /// Ends the interaction of `given` by its outcome in `tx`, the caller's locked transaction,
    /// and writes the step's plan with it. The caller rolls `tx` back on [`Ending::Rollback`]:
    /// a refused answer ([`Written::Refused`]), an item without an active run or an interaction
    /// of another run ([`Written::NoActiveRun`]), and a closing run that does not take the
    /// answer ([`Written::Closing`]). Every error rolls it back too.
    pub(crate) async fn answer_in(
        &self,
        tx: &LockedTx,
        given: GivenAnswer,
    ) -> Result<Ending, WriterError> {
        let record = match PgJobQueue::answerable_in(tx, &given.interaction).await? {
            Answered::Accepted(record) => record,
            Answered::Refused(refusal) => return Ok(Ending::Rollback(Written::Refused(refusal))),
        };
        let project = record.project.clone();
        let Some(issue) = record.issue.clone() else {
            return Err(WriterError::OtherItem(given.interaction));
        };
        let Some(active) = self.active_in(tx, &project, &issue).await? else {
            return Ok(Ending::Rollback(Written::NoActiveRun));
        };
        if record
            .run
            .as_ref()
            .is_some_and(|run| *run != active.loaded.state.run)
        {
            return Ok(Ending::Rollback(Written::NoActiveRun));
        }
        let action = match record.kind {
            InteractionKind::HumanCall => {
                let stored = active
                    .loaded
                    .jobs
                    .get(&record.job)
                    .ok_or_else(|| WriterError::UnknownJob(record.job.clone()))?;
                let payload = CallPayload::from_value(&stored.payload)?;
                let call = placed(
                    &active.program,
                    &active.loaded.state,
                    &Plan::default(),
                    &FrameRef::Stored(payload.frame),
                    &payload.place,
                )?;
                let action = call.occurrence.action.clone().ok_or_else(|| {
                    WriterError::Step(format!("the human call {} has no action", call.path))
                })?;
                Some(action)
            }
            InteractionKind::Escalation | InteractionKind::Cancelled => None,
            other => return Err(WriterError::NoOutcomes(other)),
        };
        let asked = match (&action, record.kind) {
            (Some(action), _) => Asked::HumanCall(action),
            (None, InteractionKind::Cancelled) => Asked::Cancelled,
            (None, _) => Asked::Escalation,
        };
        let decided = match decide(
            asked,
            &record.subject,
            Given {
                outcome: &given.outcome,
                text: given.text.as_deref(),
                review_url: given.review_url.as_deref(),
                subject_sha256: given.subject_sha256.as_deref(),
            },
        ) {
            Ok(decided) => decided,
            Err(refusal) => return Ok(Ending::Rollback(Written::Refused(refusal))),
        };
        let mut outputs = Vec::new();
        if let (true, Some(text)) = (decided.steer, &decided.text) {
            outputs.push(self.put_steer(tx, text, &given.answerer).await?);
        }
        let answer = Answer {
            outcome: Some(decided.outcome.to_string()),
            answer: decided
                .text
                .map_or(Value::Null, |text| json!({ "text": text })),
            answerer: given.answerer,
            source_url: given.review_url,
        };
        let finish = Finish::Answer {
            interaction: given.interaction,
            answer,
            ending: given.ending,
            outputs,
        };
        self.step_in(tx, active, &project, &issue, finish).await
    }

    /// Puts the steer document of `text`, given by `answerer` now, in the blob store, and gives
    /// it as the `steer` output.
    async fn put_steer(
        &self,
        tx: &LockedTx,
        text: &str,
        answerer: &Answerer,
    ) -> Result<(Name, Sha256), WriterError> {
        let author = match answerer {
            Answerer::Login { login, .. } | Answerer::Linked { login, .. } => login.clone(),
            Answerer::Identity { identity, .. } => identity.0.clone(),
        };
        let now = PgJobQueue::clock_in(tx).await?;
        let steer = SteerData {
            text: text.to_owned(),
            kind: SteerSource::Answer,
            author,
            time: format_rfc3339_utc(now),
            edited_at: None,
            url: None,
            via: SteerVia::Account,
        };
        let bytes =
            serde_json::to_vec(&steer).map_err(|error| WriterError::Document(error.to_string()))?;
        let sha256 = sha256_hex(&bytes);
        self.blobs
            .put(&sha256, &bytes)
            .await
            .map_err(|error| WriterError::Blobs(error.to_string()))?;
        let name = Name::parse(STEER_OUTPUT)
            .map_err(|error| WriterError::Step(format!("the steer output's name: {error:?}")))?;
        Ok((name, Sha256(sha256)))
    }
}
