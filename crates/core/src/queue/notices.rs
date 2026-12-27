//! Notices: raising one under its key, acknowledging it and clearing it, each in the caller's
//! [`LockedTx`]. The rules are the domain's ([`raise_rule`], [`acknowledgeable`]); a notice's job
//! belongs to its project and has no work item, so no path that acts on a work item reaches it.
//!
//! Each operation writes a job-log row when it changes something: the insert's
//! `interaction_opened`, the replacement's `interaction_changed` and the ending's
//! `interaction_ended`.

use std::time::Duration;

use mintswarm_domain::ids::{InteractionId, IssueNumber, JobId, ProjectId};
use mintswarm_domain::interaction::InteractionEnding;
use mintswarm_domain::interaction::notice::{
    ACKNOWLEDGED, Acknowledger, FoundNotice, NoticeContent, NoticeHeader, NoticeKey, RaiseAction,
    Recipients, acknowledgeable, raise_rule,
};
use mintswarm_proto::job::interaction::{
    Answered, EndedInteraction, InteractionPull, NewInteraction, RecordedJob,
};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{NewJob, NewJobScope, ServiceScope};
use mintswarm_proto::job::v1::{Executor, InteractionKind};
use serde_json::{Value, json};
use tokio_postgres::Row;
use uuid::Uuid;

use super::interactions::check_reason;
use super::locked::LockedTx;
use super::postgres::{ChargedJob, PgJobQueue, PgJobQueueError};
use super::rows::{get, job_id, json_text, to_bigint};
use super::{InteractionOutcome, sql};

/// The kind of every notice.
const NOTICE: InteractionKind = InteractionKind::Notice;

/// A notice to raise: its key and recipients, what it shows, and the issue or the pull request it
/// names, at most one of the two.
#[derive(Clone, Debug, PartialEq)]
pub struct NewNotice {
    /// Its key and recipients.
    pub header: NoticeHeader,
    /// What it shows.
    pub content: NoticeContent,
    /// The issue it names, if any.
    pub issue: Option<IssueNumber>,
    /// The pull request it names, if any.
    pub pull: Option<InteractionPull>,
}

/// An open notice: its job and its interaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenNotice {
    /// Its job.
    pub job: JobId,
    /// Its interaction.
    pub interaction: InteractionId,
}

/// What raising a key did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Raised {
    /// No notice had the key: this one opened.
    Opened(OpenNotice),
    /// The open notice of the key showed something else: its content and recipients were replaced.
    Replaced(OpenNotice),
    /// The open notice of the key already showed this: nothing changed.
    Unchanged(OpenNotice),
    /// The notice of the key has ended: nothing opened.
    Ended(InteractionId),
}

/// What clearing a key did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cleared {
    /// The open notice of the key ended as withdrawn.
    Withdrawn(EndedInteraction),
    /// No open notice has the key: nothing changed.
    NotOpen,
}

/// The notice of a key, as `sql::NOTICE_BY_KEY` reads it.
struct Stored {
    interaction: Uuid,
    job: i64,
    subject: Value,
    recipients: Recipients,
    ended: bool,
    /// The issue it names.
    issue: Option<i64>,
    /// The repository and number of the pull request it names.
    pull: Option<(String, i64)>,
}

impl Stored {
    /// Whether it names the issue and the pull request `notice` names; repositories are compared
    /// without ASCII case.
    fn names_target_of(&self, notice: &NewNotice) -> Result<bool, PgJobQueueError> {
        let issue = notice
            .issue
            .as_ref()
            .map(|issue| to_bigint(issue.0, "issue"))
            .transpose()?;
        let pull = match (&notice.pull, &self.pull) {
            (None, None) => true,
            (Some(given), Some((repository, number))) => {
                given.repository.eq_ignore_ascii_case(repository)
                    && to_bigint(given.number.0, "pull")? == *number
            }
            _ => false,
        };
        Ok(issue == self.issue && pull)
    }

    fn open(&self) -> OpenNotice {
        OpenNotice {
            job: job_id(self.job),
            interaction: InteractionId(self.interaction.to_string()),
        }
    }
}

/// One row of `sql::NOTICE_BY_KEY`.
fn stored(row: &Row) -> Result<Stored, PgJobQueueError> {
    let subject: String = get(row, 2)?;
    let invalid = |error: String| PgJobQueueError::OutOfRange(format!("a notice's {error}"));
    Ok(Stored {
        interaction: get(row, 0)?,
        job: get(row, 1)?,
        subject: serde_json::from_str(&subject)
            .map_err(|error| invalid(format!("subject: {error}")))?,
        recipients: Recipients::from_parts(get(row, 3)?, get(row, 4)?)
            .map_err(|error| invalid(error.to_string()))?,
        ended: get(row, 5)?,
        issue: get(row, 6)?,
        pull: match (get::<Option<String>>(row, 7)?, get::<Option<i64>>(row, 8)?) {
            (Some(repository), Some(number)) => Some((repository, number)),
            _ => None,
        },
    })
}

/// The notice of `key` in `project`, open or ended; `None` when the project never raised it.
async fn by_key_in(
    tx: &LockedTx,
    project: &ProjectId,
    key: &NoticeKey,
) -> Result<Option<Stored>, PgJobQueueError> {
    tx.query_opt(sql::NOTICE_BY_KEY, &[&project.0, &key.as_str()])
        .await?
        .map(|row| stored(&row))
        .transpose()
}

impl PgJobQueue {
    /// Raises `notice` in `project` under its key, as [`raise_rule`] decides: opens it when the
    /// project never raised the key, replaces the content and recipients of the open notice of the
    /// key when they differ, and does nothing when they do not or when that notice has ended. A
    /// notice that names both an issue and a pull request is [`PgJobQueueError::KindScope`].
    ///
    /// A key names one occurrence, so its target, the issue or pull request it names or neither, is
    /// fixed at the first raise: raising the key of an open notice with another target is
    /// [`PgJobQueueError::KindScope`] too, before any write. Once the notice has ended, a raise does
    /// nothing whatever it names.
    #[cfg_attr(
        not(all(test, feature = "pg-tests")),
        expect(
            dead_code,
            reason = "the sources of #1865, #1872 and #144 and the answer of #1966 call them"
        )
    )]
    pub(crate) async fn raise_notice_in(
        tx: &LockedTx,
        project: &ProjectId,
        notice: NewNotice,
    ) -> Result<Raised, PgJobQueueError> {
        let found = by_key_in(tx, project, &notice.header.key).await?;
        if let Some(stored) = &found
            && !stored.ended
            && !stored.names_target_of(&notice)?
        {
            return Err(PgJobQueueError::KindScope(Kind::Interaction(NOTICE)));
        }
        let shown = found.as_ref().map(|stored| {
            if stored.ended {
                FoundNotice::Ended
            } else {
                FoundNotice::Open {
                    subject: &stored.subject,
                    recipients: &stored.recipients,
                }
            }
        });
        let action = raise_rule(shown, &notice.content, &notice.header.recipients);
        match (action, found) {
            (RaiseAction::Open, _) => open_in(tx, project, notice).await.map(Raised::Opened),
            (RaiseAction::Replace, Some(stored)) => {
                let recipients = &notice.header.recipients;
                tx.execute(
                    sql::REPLACE_NOTICE,
                    &[
                        &stored.interaction,
                        &json_text(&notice.content.to_subject()),
                        &recipients.logins(),
                        &recipients.teams(),
                    ],
                )
                .await?;
                tx.interaction_changed(stored.job);
                Ok(Raised::Replaced(stored.open()))
            }
            (RaiseAction::Unchanged, Some(stored)) => Ok(Raised::Unchanged(stored.open())),
            (RaiseAction::Nothing, Some(stored)) => {
                Ok(Raised::Ended(InteractionId(stored.interaction.to_string())))
            }
            (RaiseAction::Replace | RaiseAction::Unchanged | RaiseAction::Nothing, None) => Err(
                PgJobQueueError::OutOfRange("a raise found no notice it acts on".to_owned()),
            ),
        }
    }

    /// Ends the open notice `interaction` as acknowledged by `acknowledger`, for everybody, when
    /// they were shown the content whose digest is `subject_sha256` and [`acknowledgeable`] lets
    /// them. The refusals of [`PgJobQueue::answerable_in`] come first, then
    /// [`AnswerRefusal::NotPermitted`] and [`AnswerRefusal::StaleSubject`]; each is found before
    /// the first write, and the caller rolls back on it. An interaction of another kind is
    /// [`PgJobQueueError::KindScope`].
    ///
    /// [`AnswerRefusal::NotPermitted`]: mintswarm_domain::interaction::AnswerRefusal::NotPermitted
    /// [`AnswerRefusal::StaleSubject`]: mintswarm_domain::interaction::AnswerRefusal::StaleSubject
    #[cfg_attr(
        not(all(test, feature = "pg-tests")),
        expect(
            dead_code,
            reason = "the sources of #1865, #1872 and #144 and the answer of #1966 call them"
        )
    )]
    pub(crate) async fn acknowledge_notice_in(
        tx: &LockedTx,
        interaction: &InteractionId,
        subject_sha256: &str,
        acknowledger: Acknowledger,
    ) -> Result<Answered<EndedInteraction>, PgJobQueueError> {
        let record = match Self::answerable_in(tx, interaction).await? {
            Answered::Accepted(record) => record,
            Answered::Refused(refusal) => return Ok(Answered::Refused(refusal)),
        };
        if record.kind != NOTICE {
            return Err(PgJobQueueError::KindScope(Kind::Interaction(record.kind)));
        }
        let header = record.notice.as_ref().ok_or_else(|| {
            PgJobQueueError::OutOfRange(format!("notice {} has no key", record.id.0))
        })?;
        if let Err(refusal) = acknowledgeable(
            &acknowledger,
            &header.recipients,
            subject_sha256,
            &record.subject,
        ) {
            return Ok(Answered::Refused(refusal));
        }
        let (identity, login, client) = acknowledger.answerer.into_parts();
        let outcome = InteractionOutcome {
            outcome: Some(ACKNOWLEDGED.to_owned()),
            identity,
            login,
            client: Some(client),
            ..InteractionOutcome::of(InteractionEnding::Answered)
        };
        Self::end_interaction_in(tx, &record.job, &outcome, Vec::new(), Vec::new()).await?;
        Ok(Answered::Accepted(EndedInteraction {
            interaction: record.id,
            job: record.job,
            kind: NOTICE,
        }))
    }

    /// Ends the open notice of `key` in `project` as withdrawn with `reason`, its source's word
    /// that the condition has gone. A blank reason is [`JobRefusal::NoReason`] before any write; a
    /// key whose notice has ended, or that the project never raised, changes nothing.
    ///
    /// [`JobRefusal::NoReason`]: super::JobRefusal::NoReason
    #[cfg_attr(
        not(all(test, feature = "pg-tests")),
        expect(
            dead_code,
            reason = "the sources of #1865, #1872 and #144 and the answer of #1966 call them"
        )
    )]
    pub(crate) async fn clear_notice_in(
        tx: &LockedTx,
        project: &ProjectId,
        key: &NoticeKey,
        reason: &str,
    ) -> Result<Cleared, PgJobQueueError> {
        check_reason(InteractionEnding::Withdrawn, Some(reason))?;
        let Some(stored) = by_key_in(tx, project, key).await? else {
            return Ok(Cleared::NotOpen);
        };
        if stored.ended {
            return Ok(Cleared::NotOpen);
        }
        let outcome = InteractionOutcome {
            reason: Some(reason.to_owned()),
            ..InteractionOutcome::of(InteractionEnding::Withdrawn)
        };
        let open = stored.open();
        Self::end_interaction_in(tx, &open.job, &outcome, Vec::new(), Vec::new()).await?;
        Ok(Cleared::Withdrawn(EndedInteraction {
            interaction: open.interaction,
            job: open.job,
            kind: NOTICE,
        }))
    }
}

/// Inserts `notice` in `project` as an interactive notice job of the project with its record, and
/// gives its job and interaction.
async fn open_in(
    tx: &LockedTx,
    project: &ProjectId,
    notice: NewNotice,
) -> Result<OpenNotice, PgJobQueueError> {
    if notice.issue.is_some() && notice.pull.is_some() {
        return Err(PgJobQueueError::KindScope(Kind::Interaction(NOTICE)));
    }
    let job = NewJob {
        scope: NewJobScope::Service(ServiceScope {
            project: project.clone(),
            issue: None,
        }),
        kind: Kind::Interaction(NOTICE),
        executor: Executor::Interactive,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    };
    let record = NewInteraction {
        issue: notice.issue,
        pull: notice.pull,
        notice: Some(notice.header),
        subject: notice.content.to_subject(),
        ..NewInteraction::default()
    };
    let charged = ChargedJob::from(RecordedJob {
        job,
        record: Some(record),
    });
    let job = PgJobQueue::insert_in(tx, vec![charged], Vec::new())
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| PgJobQueueError::OutOfRange("a notice's insert gave no job".to_owned()))?;
    let record = PgJobQueue::interaction_of_job_in(tx, &job)
        .await?
        .ok_or_else(|| {
            PgJobQueueError::OutOfRange(format!("notice job {} has no record", job.0))
        })?;
    Ok(OpenNotice {
        job,
        interaction: record.id,
    })
}
