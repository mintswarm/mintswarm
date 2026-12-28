//! The question sets a running attempt puts to a person (#926 design §6.2 and §4.4), at the
//! three places they open and end, each in the caller's locked transaction:
//!
//! - [`PgJobQueue::open_question_set_in`] checks a set, stores its ask and opens its interaction
//!   jobs through the queue's insert rule, or gives the first acknowledgement again on a resend;
//! - [`PgJobQueue::withdraw_assumptions_in`] withdraws the open assumptions of attempts that
//!   ended neither suspended nor successful;
//! - [`PgJobQueue::close_assumptions_in`] closes a work item's open assumptions when its
//!   `release` completes.
//!
//! None of them is tied to the runner link: they take an attempt and its questions, so a
//! session's document can open and withdraw sets the same way.

use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::ids::{AttemptId, IssueNumber, JobId, ProjectId};
use mintswarm_domain::interaction::question_set::{
    Decision, Role, SetQuestion, decide, question_reference, set_reference,
};
use mintswarm_domain::interaction::{AskKind, EndingRule, Extent, InteractionEnding};
use mintswarm_proto::check::question_set_violations;
use mintswarm_proto::job::interaction::{NewAsk, NewInteraction, RecordedJob};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{EdgeEnd, NewEdge, NewJob, NewJobScope, NewWorkItem};
use mintswarm_proto::job::v1::{BlockReason, Executor, InteractionKind};
use mintswarm_proto::runner::v1::{
    Question, QuestionKind, QuestionSetOpened, QuestionSetRefusal, QuestionSetRefused,
    question_set_acknowledgement,
};
use mintswarm_proto::serde_naming;
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

use super::interactions::{Named, delete_in};
use super::locked::LockedTx;
use super::postgres::{ChargedJob, PgJobQueue, PgJobQueueError};
use super::rows::{get, job_key, to_bigint};
use super::{InteractionOutcome, sql};

/// The outcome name of an assumption that its item's `release` closed before anyone reviewed it.
pub(crate) const UNREVIEWED: &str = "unreviewed";

/// The attempt that asks a question set, and the request it asks under.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SetAsker {
    /// The asking job.
    pub(crate) job: JobId,
    /// Its work item, which already exists while the job does.
    pub(crate) item: NewWorkItem,
    /// The asking attempt.
    pub(crate) attempt: AttemptId,
    /// The request's id, which a resend repeats.
    pub(crate) request_id: Uuid,
    /// The asking agent, as the pinned definitions name it.
    pub(crate) agent: String,
}

/// What a question set's opening gives: the opened set, or a refusal that the caller rolls back.
pub(crate) type SetResult = question_set_acknowledgement::Result;

/// A refusal for `reason` with `violations`.
pub(crate) fn refused(
    reason: QuestionSetRefusal,
    violations: Vec<mintswarm_proto::runner::v1::QuestionSetViolation>,
) -> SetResult {
    SetResult::Refused(QuestionSetRefused {
        reason: reason.into(),
        violations,
    })
}

/// The role of a question of the raw `kind`; `None` for a kind this build does not know, which
/// the field rules refuse.
fn role(kind: i32) -> Option<Role> {
    match QuestionKind::try_from(kind).ok()? {
        QuestionKind::MustDecide | QuestionKind::Recommended => Some(Role::Blocking),
        QuestionKind::Assumption => Some(Role::Assumption),
        QuestionKind::Unspecified => None,
    }
}

/// `value` in serde naming, as an ask or a subject stores it.
fn stored<M: prost::Message + prost::Name>(value: &M) -> Result<Value, PgJobQueueError> {
    serde_naming::to_value(value)
        .map_err(|error| PgJobQueueError::OutOfRange(format!("a question: {error}")))
}

/// `questions` in serde naming, under `questions`.
fn questions_json(questions: &[&Question]) -> Result<Value, PgJobQueueError> {
    let questions = questions
        .iter()
        .map(|question| stored(*question))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({ "questions": questions }))
}

/// The interaction job of `kind` in `item`, with `record`.
fn interaction_job(
    item: &NewWorkItem,
    kind: InteractionKind,
    record: NewInteraction,
) -> ChargedJob {
    ChargedJob::from(RecordedJob {
        job: NewJob {
            scope: NewJobScope::Item(item.clone()),
            kind: Kind::Interaction(kind),
            executor: Executor::Interactive,
            requirements: json!({}),
            payload: json!({}),
            priority: 0,
            delay: Duration::ZERO,
            coalesce_key: None,
        },
        record: Some(record),
    })
}

impl PgJobQueue {
    /// Opens the question set `questions` that `asker` asks, in the caller's locked transaction,
    /// after the caller checked the asking attempt's fence, and gives the acknowledgement's
    /// result. In this order:
    ///
    /// 1. A question-set ask the job made under the request id is a resend: the first
    ///    acknowledgement is read again and nothing is written. An ask of another kind under it
    ///    is refused `STALE_FENCE`.
    /// 2. Questions that break the question rules are refused `VIOLATIONS` with every violation,
    ///    as [`question_set_violations`] lists them.
    /// 3. Otherwise one `answer` interaction holds the blocking questions, when there are any:
    ///    it blocks the asking job, the item's live `release` when it has one, and assigns the
    ///    item's owner when it has one. Each assumption gets an `assumption` interaction with its
    ///    question id, which blocks nothing and assigns nobody. They are inserted in one call,
    ///    each with its record, and share one ask.
    ///
    /// A refusal writes nothing, and the caller rolls back on it as on any refusal.
    pub(crate) async fn open_question_set_in(
        tx: &LockedTx,
        asker: &SetAsker,
        questions: &[Question],
    ) -> Result<SetResult, PgJobQueueError> {
        let job = job_key(&asker.job)?;
        let found = tx
            .query_opt(sql::ASK_FIND, &[&job, &asker.request_id])
            .await?;
        let replay: Option<Uuid> = match &found {
            Some(row) if get::<String>(row, 1)? != AskKind::QuestionSet.as_str() => {
                return Ok(refused(QuestionSetRefusal::StaleFence, Vec::new()));
            }
            Some(row) => Some(get(row, 0)?),
            None => None,
        };
        let violations = question_set_violations(questions);
        let set: Vec<SetQuestion> = questions
            .iter()
            .filter_map(|question| {
                Some(SetQuestion {
                    id: question.id.clone(),
                    role: role(question.kind)?,
                })
            })
            .collect();
        let decision = decide(replay.is_some(), !violations.is_empty(), &set);
        let (blocking, assumptions) = match (decision, replay) {
            (Decision::Replay, Some(ask)) => return acknowledgement_in(tx, ask).await,
            (Decision::Replay, None) => {
                return Err(PgJobQueueError::OutOfRange(
                    "a replay without its ask".to_owned(),
                ));
            }
            (Decision::Violations, _) => {
                let violations = violations.iter().map(|violation| violation.to_wire());
                return Ok(refused(
                    QuestionSetRefusal::Violations,
                    violations.collect(),
                ));
            }
            (
                Decision::Open {
                    blocking,
                    assumptions,
                },
                _,
            ) => (blocking, assumptions),
        };
        let item = &asker.item;
        let issue = to_bigint(item.issue.0, "issue")?;
        let owner: Option<String> = tx
            .query_opt(sql::ITEM_OWNER, &[&item.project.0, &issue])
            .await?
            .map(|row| get(&row, 0))
            .transpose()?;
        let release = Self::item_jobs_in(tx, &item.project, &item.issue)
            .await?
            .release;
        let of = |id: &str| questions.iter().find(|question| question.id == id);
        let ask = NewAsk {
            kind: AskKind::QuestionSet,
            job: asker.job.clone(),
            attempt: asker.attempt.clone(),
            request_id: asker.request_id.to_string(),
            agent: asker.agent.clone(),
            request: questions_json(&questions.iter().collect::<Vec<_>>())?,
        };
        let mut jobs = Vec::new();
        let mut edges = Vec::new();
        if !blocking.is_empty() {
            let shown: Vec<&Question> = blocking.iter().filter_map(|id| of(id)).collect();
            jobs.push(interaction_job(
                item,
                InteractionKind::Answer,
                NewInteraction {
                    ask: Some(ask.clone()),
                    subject: questions_json(&shown)?,
                    assigned_logins: owner.into_iter().collect(),
                    ..NewInteraction::default()
                },
            ));
            edges.push(NewEdge {
                blocked: EdgeEnd::Job(asker.job.clone()),
                blocker: EdgeEnd::New(0),
                reason: BlockReason::Interaction,
            });
            if let Some(release) = release {
                edges.push(NewEdge {
                    blocked: EdgeEnd::Job(release),
                    blocker: EdgeEnd::New(0),
                    reason: BlockReason::Pipeline,
                });
            }
        }
        for id in &assumptions {
            let question = of(id).ok_or_else(|| {
                PgJobQueueError::OutOfRange(format!("assumption {id:?} is not in the set"))
            })?;
            jobs.push(interaction_job(
                item,
                InteractionKind::Assumption,
                NewInteraction {
                    ask: Some(ask.clone()),
                    question: Some(id.clone()),
                    subject: stored(question)?,
                    ..NewInteraction::default()
                },
            ));
        }
        Self::insert_in(tx, jobs, edges).await?;
        let row = tx
            .query_one(sql::ASK_FIND, &[&job, &asker.request_id])
            .await?;
        acknowledgement_in(tx, get(&row, 0)?).await
    }

    /// Withdraws the open assumptions that the `attempts` asked, in the caller's locked
    /// transaction, as a deletion inside a run whose ending is `withdrawn` with `reason`. An
    /// answered set and the assumptions of other attempts stay as they are.
    pub(crate) async fn withdraw_assumptions_in(
        tx: &LockedTx,
        attempts: &[String],
        reason: &str,
    ) -> Result<(), PgJobQueueError> {
        if attempts.is_empty() {
            return Ok(());
        }
        let keys: Vec<i64> = tx
            .query(sql::ATTEMPT_ASSUMPTIONS, &[&attempts])
            .await?
            .iter()
            .map(|row| get(row, 0))
            .collect::<Result<_, _>>()?;
        if keys.is_empty() {
            return Ok(());
        }
        let rule = EndingRule {
            ending: DeletionReason::Withdrawn,
            reason: reason.to_owned(),
            extent: Extent::Run,
        };
        delete_in(tx, &keys, &[], Named::ByExtent, Some(&rule)).await?;
        Ok(())
    }

    /// Ends each open assumption of the work item of `project` and `issue` as `closed`, with the
    /// outcome `unreviewed`, and sets its `closed_at`, in the caller's locked transaction: the
    /// item's `release` completes, and nobody can overrule them any more. `end_leased_in` calls it
    /// for a leased `release`, and the completion of a `release` on unblocking will call it too
    /// (planned, with that completion).
    pub(crate) async fn close_assumptions_in(
        tx: &LockedTx,
        project: &ProjectId,
        issue: &IssueNumber,
    ) -> Result<(), PgJobQueueError> {
        let issue = to_bigint(issue.0, "issue")?;
        let keys: Vec<i64> = tx
            .query(sql::ITEM_OPEN_ASSUMPTIONS, &[&project.0, &issue])
            .await?
            .iter()
            .map(|row| get(row, 0))
            .collect::<Result<_, _>>()?;
        let outcome = InteractionOutcome {
            outcome: Some(UNREVIEWED.to_owned()),
            ..InteractionOutcome::of(InteractionEnding::Closed)
        };
        for key in &keys {
            let job = super::rows::job_id(*key);
            Self::end_interaction_in(tx, &job, &outcome, Vec::new(), Vec::new()).await?;
        }
        tx.execute(sql::CLOSE_INTERACTIONS, &[&keys]).await?;
        Ok(())
    }
}

/// The opened set of the question-set ask `ask`, read from its stored rows, so that an opening
/// and its resend give the same acknowledgement.
async fn acknowledgement_in(tx: &LockedTx, ask: Uuid) -> Result<SetResult, PgJobQueueError> {
    let row = tx.query_one(sql::QUESTION_SET_ACK, &[&ask]).await?;
    let rank: i64 = get(&row, 0)?;
    let rank =
        u64::try_from(rank).map_err(|_| PgJobQueueError::OutOfRange(format!("set rank {rank}")))?;
    let assumptions: Vec<Option<String>> = get(&row, 1)?;
    let reference = set_reference(rank);
    let assumptions = assumptions
        .into_iter()
        .map(|id| {
            id.map(|id| question_reference(&reference, &id))
                .ok_or_else(|| {
                    PgJobQueueError::OutOfRange(format!(
                        "an assumption of ask {ask} has no question"
                    ))
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(SetResult::Opened(QuestionSetOpened {
        reference,
        assumptions,
        blocks: get(&row, 2)?,
    }))
}
