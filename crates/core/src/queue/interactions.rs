//! The permanent records of interaction jobs, at the two places every path passes: the insert
//! writes them with the jobs ([`RecordWriter`]), and the one deletion writes how each of them
//! ended ([`delete_in`], [`write_outcome_in`]). Both run in the caller's locked transaction, and
//! report to it each interaction they open, end or leave with no blocker, for the job-log rows
//! [`LockedTx::finish`] appends. Both also plan the assignment job of an interaction that assigns
//! someone ([`plan_for_in`]).

use mintswarm_domain::ids::{InteractionId, RunId};
use mintswarm_domain::interaction::{EndingRule, Extent, InteractionEnding};
use mintswarm_proto::job::interaction::{EndedInteraction, NewAsk, NewInteraction};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{NewJobScope, NewWorkItem};
use mintswarm_proto::job::v1::InteractionKind;
use uuid::Uuid;

use super::assignees::plan_for_in;
use super::locked::LockedTx;
use super::postgres::{ChargedJob, JobRefusal, PgJobQueueError, seconds};
use super::rows::{self, get, job_id, job_key, json_text, to_bigint};
use super::{InteractionOutcome, sql};
use crate::watch;

/// The kinds that a deletion inside a run leaves for a person.
const OUTLIVES_A_RUN: [InteractionKind; 2] =
    [InteractionKind::Escalation, InteractionKind::Cancelled];

/// The error unless `job` has a record exactly when its kind takes one.
pub(super) fn check_record(
    kind: Kind,
    record: Option<&NewInteraction>,
) -> Result<(), PgJobQueueError> {
    match (kind.has_record(), record) {
        (true, None) => Err(PgJobQueueError::MissingRecord(kind)),
        (false, Some(_)) => Err(PgJobQueueError::UnexpectedRecord(kind)),
        (true, Some(_)) | (false, None) => Ok(()),
    }
}

/// [`check_record`] over every one of `jobs`.
pub(super) fn check_records(jobs: &[ChargedJob]) -> Result<(), PgJobQueueError> {
    jobs.iter()
        .try_for_each(|charged| check_record(charged.job.job.kind, charged.job.record.as_ref()))
}

/// The id to mint after `newest`.
fn next_id(newest: Option<Uuid>) -> Result<Uuid, PgJobQueueError> {
    watch::next_id(newest).map_err(|error| PgJobQueueError::OutOfRange(error.to_string()))
}

/// `text`, the caller's id of `what`, as a UUID.
fn uuid(text: &str, what: &str) -> Result<Uuid, PgJobQueueError> {
    Uuid::parse_str(text)
        .map_err(|_| PgJobQueueError::OutOfRange(format!("{what} {text:?} is not a UUID")))
}

/// Writes the records of one call's new interaction jobs, in order. Each id follows the newest
/// stored one, read under the lock, so ids ascend in the order the interactions open whatever the
/// clocks of the plane's instances say.
#[derive(Default)]
pub(super) struct RecordWriter {
    /// The id this call wrote last.
    newest: Option<Uuid>,
}

impl RecordWriter {
    /// Writes `record` for the job `key` of `kind` in `scope`, in the open transaction, and plans
    /// its issue's assignment job when it assigns someone.
    ///
    /// A work item's record names no pull request, and is written with its project and issue. A
    /// review request's record, with no work item, names its pull request, whose number is the
    /// service scope's `issue`, and asks nothing: it is written with its project, repository and
    /// pull, and no issue. A notice's record, in a service scope with no number, asks nothing,
    /// carries its key and recipients, and names at most one of `record.issue` and `record.pull`:
    /// it is written with its project, that issue or pull, the key and the recipients. Every other
    /// combination, such as another kind with `notice` or `issue` set, is
    /// [`PgJobQueueError::KindScope`].
    pub(super) async fn write(
        &mut self,
        tx: &LockedTx,
        key: i64,
        kind: Kind,
        scope: &NewJobScope,
        record: &NewInteraction,
    ) -> Result<(), PgJobQueueError> {
        let notice = kind == Kind::Interaction(InteractionKind::Notice);
        let plain = !notice && record.issue.is_none() && record.notice.is_none();
        let (project, issue, repository, pull, ask) = match (scope, &record.pull) {
            (NewJobScope::Item(item), None) if plain => {
                let issue = to_bigint(item.issue.0, "issue")?;
                let ask = match &record.ask {
                    Some(ask) => Some(ask_in(tx, item, issue, ask).await?),
                    None => None,
                };
                (&item.project, Some(issue), None, None, ask)
            }
            (NewJobScope::Service(service), Some(pull))
                if plain
                    && kind.may_lack_work_item()
                    && record.ask.is_none()
                    && service.issue.as_ref().map(|issue| issue.0) == Some(pull.number.0) =>
            {
                let number = to_bigint(pull.number.0, "pull")?;
                (
                    &service.project,
                    None,
                    Some(pull.repository.as_str()),
                    Some(number),
                    None,
                )
            }
            (NewJobScope::Service(service), pull)
                if notice
                    && service.issue.is_none()
                    && record.ask.is_none()
                    && record.notice.is_some()
                    && (record.issue.is_none() || pull.is_none()) =>
            {
                let issue = record
                    .issue
                    .as_ref()
                    .map(|issue| to_bigint(issue.0, "issue"))
                    .transpose()?;
                let number = pull
                    .as_ref()
                    .map(|pull| to_bigint(pull.number.0, "pull"))
                    .transpose()?;
                (
                    &service.project,
                    issue,
                    pull.as_ref().map(|pull| pull.repository.as_str()),
                    number,
                    None,
                )
            }
            _ => return Err(PgJobQueueError::KindScope(kind)),
        };
        let (notice_key, logins, teams) = match &record.notice {
            Some(header) => (
                Some(header.key.as_str()),
                header.recipients.logins(),
                header.recipients.teams(),
            ),
            None => (None, &[][..], &[][..]),
        };
        let run = record
            .run
            .as_ref()
            .map(|RunId(run)| uuid(run, "run id"))
            .transpose()?;
        let newest = match self.newest {
            Some(newest) => Some(newest),
            None => tx
                .query_opt(sql::NEWEST_INTERACTION, &[])
                .await?
                .map(|row| get(&row, 0))
                .transpose()?,
        };
        let id = next_id(newest)?;
        tx.execute(
            sql::INSERT_INTERACTION,
            &[
                &id,
                &project.0,
                &issue,
                &rows::kind_name(kind)?,
                &key,
                &run,
                &record.call_path,
                &ask,
                &record.question,
                &json_text(&record.subject),
                &record.assigned_logins,
                &record.deadline.map(seconds),
                &repository,
                &pull,
                &notice_key,
                &logins,
                &teams,
            ],
        )
        .await?;
        self.newest = Some(id);
        tx.interaction_opened(key);
        plan_for_in(tx, id).await
    }
}

/// The id of the row of `ask`, inserted for `item` and its number `issue` when its job has none
/// under its request id.
async fn ask_in(
    tx: &LockedTx,
    item: &NewWorkItem,
    issue: i64,
    ask: &NewAsk,
) -> Result<Uuid, PgJobQueueError> {
    let job = job_key(&ask.job)?;
    let request_id = uuid(&ask.request_id, "request id")?;
    if let Some(row) = tx.query_opt(sql::ASK_FIND, &[&job, &request_id]).await? {
        return get(&row, 0);
    }
    let newest = tx
        .query_opt(sql::NEWEST_ASK, &[])
        .await?
        .map(|row| get(&row, 0))
        .transpose()?;
    let id = next_id(newest)?;
    tx.execute(
        sql::INSERT_ASK,
        &[
            &id,
            &item.project.0,
            &issue,
            &ask.kind.as_str(),
            &job,
            &ask.attempt.0,
            &request_id,
            &ask.agent,
            &json_text(&ask.request),
        ],
    )
    .await?;
    Ok(id)
}

/// The refusal of an `ending` that needs a reason and is given none.
pub(super) fn check_reason(
    ending: InteractionEnding,
    reason: Option<&str>,
) -> Result<(), PgJobQueueError> {
    if ending.needs_reason() && reason.is_none_or(|reason| reason.trim().is_empty()) {
        return Err(PgJobQueueError::Refused(JobRefusal::NoReason));
    }
    Ok(())
}

/// Writes `outcome` as the ending of the interaction `id` of job `key`, in the open transaction.
/// Every ending is written here, in the transaction that deletes the interaction's job, and plans
/// its issue's assignment job when the interaction assigned someone.
pub(super) async fn write_outcome_in(
    tx: &LockedTx,
    key: i64,
    id: Uuid,
    outcome: &InteractionOutcome,
) -> Result<(), PgJobQueueError> {
    tx.execute(
        sql::INSERT_OUTCOME,
        &[
            &id,
            &outcome.ending.as_str(),
            &outcome.outcome,
            &json_text(&outcome.answer),
            &outcome.reason,
            &outcome.identity.as_ref().map(|identity| &identity.0),
            &outcome.login,
            &outcome.client.map(|client| client.as_str()),
            &outcome.source_url,
        ],
    )
    .await?;
    tx.interaction_ended(key);
    plan_for_in(tx, id).await
}

/// Gives a new `open_since` to those of the jobs `keys` that are left with no blocker, and returns
/// those among them that are interactions with a record.
pub(super) async fn refresh_open_since_in(
    tx: &LockedTx,
    keys: &[i64],
) -> Result<Vec<i64>, PgJobQueueError> {
    let mut freed = Vec::new();
    for row in tx.query(sql::REFRESH_OPEN_SINCE, &[&keys]).await? {
        if get(&row, 1)? {
            freed.push(get(&row, 0)?);
        }
    }
    Ok(freed)
}

/// What [`delete_in`] did.
#[derive(Debug, Default)]
pub(super) struct Deleted {
    /// The jobs the deleted ones blocked, whether or not they are left with no blocker.
    pub(super) left: Vec<i64>,
    /// The interactions it ended, in ascending order of job.
    pub(super) ended: Vec<EndedInteraction>,
}

/// One job a deletion takes, as `sql::DELETION` gives it.
struct Going {
    key: i64,
    kind: Kind,
    named: bool,
    interaction: Option<Uuid>,
    has_outcome: bool,
}

impl Going {
    /// Whether the deletion has to say how this job's interaction ended.
    fn needs_ending(&self) -> bool {
        self.kind.has_record() && !self.has_outcome
    }
}

/// Which jobs a deletion takes besides the interactions that block them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Named {
    /// The named ones, except an escalation and a `cancelled` interaction inside a run.
    ByExtent,
    /// Every named one: the caller ends exactly that interaction, and the extent applies to its
    /// blockers alone.
    Always,
}

/// Deletes the jobs `keys` in the open transaction, with the interactions that block them, and
/// those that block these, as [`JobQueue::delete`] says, and with every work item left with no
/// job, whose assumptions are closed. Gives a new `open_since` to every job left with no blocker.
///
/// Each deleted interaction with a record and no outcome yet gets one from `rule`: the rule's
/// ending when it is one of `keys`, and `withdrawn` otherwise. With no rule, such an interaction is
/// [`JobRefusal::NoEnding`], and no kind is left out. A rule with no reason is
/// [`JobRefusal::NoReason`]. Both come before the first write.
///
/// The blockers `keep` are never taken with the jobs they block, nor what blocks only them: they
/// stay open, and lose only their edges into the deleted jobs.
///
/// [`JobQueue::delete`]: mintswarm_proto::job::queue::JobQueue::delete
pub(super) async fn delete_in(
    tx: &LockedTx,
    keys: &[i64],
    keep: &[i64],
    named: Named,
    rule: Option<&EndingRule>,
) -> Result<Deleted, PgJobQueueError> {
    if let Some(rule) = rule {
        check_reason(rule.ending.into(), Some(&rule.reason))?;
    }
    let stay: &[InteractionKind] = match rule.map(|rule| rule.extent) {
        Some(Extent::Run) => &OUTLIVES_A_RUN,
        Some(Extent::Item) | None => &[],
    };
    let stay = stay
        .iter()
        .map(|kind| rows::kind_name(Kind::Interaction(*kind)))
        .collect::<Result<Vec<_>, _>>()?;
    let going = tx
        .query(
            sql::DELETION,
            &[&keys, &stay, &matches!(named, Named::Always), &keep],
        )
        .await?
        .iter()
        .map(|row| {
            Ok(Going {
                key: get(row, 0)?,
                kind: rows::kind(&get::<String>(row, 1)?)?,
                named: get(row, 2)?,
                interaction: get(row, 3)?,
                has_outcome: get(row, 4)?,
            })
        })
        .collect::<Result<Vec<_>, PgJobQueueError>>()?;
    let endings = going
        .iter()
        .filter(|job| job.needs_ending())
        .map(|job| ending_of(job, rule))
        .collect::<Result<Vec<_>, _>>()?;
    for ending in &endings {
        write_outcome_in(tx, ending.key, ending.id, &ending.outcome).await?;
    }
    let keys: Vec<i64> = going.iter().map(|job| job.key).collect();
    let left: Vec<i64> = tx
        .query(sql::DEPENDANTS, &[&keys])
        .await?
        .iter()
        .map(|row| get(row, 0))
        .collect::<Result<_, _>>()?;
    let items: Vec<i64> = tx
        .query(sql::DELETE_JOBS, &[&keys])
        .await?
        .iter()
        .map(|row| get::<Option<i64>>(row, 0))
        .filter_map(Result::transpose)
        .collect::<Result<_, _>>()?;
    tx.execute(sql::DELETE_EMPTY_WORK_ITEMS, &[&items]).await?;
    tx.interactions_freed(refresh_open_since_in(tx, &left).await?);
    Ok(Deleted {
        left,
        ended: endings.into_iter().map(|ending| ending.ended).collect(),
    })
}

/// An interaction's ending that a deletion writes.
struct Ending {
    key: i64,
    id: Uuid,
    ended: EndedInteraction,
    outcome: InteractionOutcome,
}

/// What `rule` writes for the interaction of `job`, which needs an ending.
fn ending_of(job: &Going, rule: Option<&EndingRule>) -> Result<Ending, PgJobQueueError> {
    let Some(rule) = rule else {
        return Err(PgJobQueueError::Refused(JobRefusal::NoEnding(job_id(
            job.key,
        ))));
    };
    let (Some(id), Kind::Interaction(kind)) = (job.interaction, job.kind) else {
        return Err(PgJobQueueError::OutOfRange(format!(
            "interaction job {} has no record",
            job.key
        )));
    };
    let ending = if job.named {
        rule.ending.into()
    } else {
        InteractionEnding::Withdrawn
    };
    let ended = EndedInteraction {
        interaction: InteractionId(id.to_string()),
        job: job_id(job.key),
        kind,
    };
    let outcome = InteractionOutcome {
        reason: Some(rule.reason.clone()),
        ..InteractionOutcome::of(ending)
    };
    Ok(Ending {
        key: job.key,
        id,
        ended,
        outcome,
    })
}
