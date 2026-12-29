//! The record of an interaction job as its caller gives it, what a store reports of the
//! interactions it ended, and a person's answer with what it got.
//!
//! Every interaction job whose kind [has a record](crate::job::kind::Kind::has_record) is inserted
//! together with a [`NewInteraction`], as a [`RecordedJob`]. The record outlives the job, so what a
//! person is shown has its one home there and never in the job's payload.

use std::time::Duration;

use mintswarm_domain::ids::{AttemptId, InteractionId, IssueNumber, JobId, PrNumber, RunId};
use mintswarm_domain::interaction::notice::NoticeHeader;
use mintswarm_domain::interaction::{AnswerRefusal, Answerer, AskKind};
use serde_json::Value;

use crate::job::queue::NewJob;
use crate::job::v1::InteractionKind;

/// The record to write with an interaction job, with the ids and times from the store. A work
/// item's record takes its project and issue from the job's scope. A record with no work item takes
/// its project from the scope, its pull request from `pull`, and a notice's issue from `issue`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NewInteraction {
    /// The issue a record with no work item names: set only for a notice, which names at most
    /// one of `issue` and `pull`.
    pub issue: Option<IssueNumber>,
    /// The pull request of a record with no work item. A work item's record names none, a review
    /// request's and an escalation's on a pull request name that pull request, and a notice's
    /// names at most one of `issue` and `pull`, or neither.
    pub pull: Option<InteractionPull>,
    /// A notice's key and recipients; set exactly for a notice.
    pub notice: Option<NoticeHeader>,
    /// The run that waits or asked, if any.
    pub run: Option<RunId>,
    /// Its call in that run.
    pub call_path: Option<String>,
    /// The request of a running attempt it belongs to, if one asked.
    pub ask: Option<NewAsk>,
    /// The question's id in that request, for an assumption.
    pub question: Option<String>,
    /// What the person is shown, by kind.
    pub subject: Value,
    /// The tracker logins the interaction assigns.
    pub assigned_logins: Vec<String>,
    /// How long after the store's own clock reads at insert its wait ends; `None` for no
    /// deadline. A store never takes an absolute time from its caller.
    pub deadline: Option<Duration>,
}

/// The pull request a record with no work item belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InteractionPull {
    /// Its repository, `owner/name`.
    pub repository: String,
    /// Its number.
    pub number: PrNumber,
}

/// One request an attempt made of a person. Every interaction of the request names it, and a store
/// keeps it once per asking job and `request_id`.
#[derive(Clone, Debug, PartialEq)]
pub struct NewAsk {
    /// What it asks for.
    pub kind: AskKind,
    /// The asking job, which may be gone before the record is.
    pub job: JobId,
    /// The asking attempt.
    pub attempt: AttemptId,
    /// The request's id, a UUID the asking side chose.
    pub request_id: String,
    /// The asking agent, as the pinned definitions name it.
    pub agent: String,
    /// The questions, or the permission request.
    pub request: Value,
}

/// A job to insert with the record of its interaction; a [`NewJob`] alone converts into one with
/// none.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordedJob {
    /// The job.
    pub job: NewJob,
    /// Its record: given exactly when the job's kind
    /// [has one](crate::job::kind::Kind::has_record).
    pub record: Option<NewInteraction>,
}

impl From<NewJob> for RecordedJob {
    fn from(job: NewJob) -> Self {
        Self { job, record: None }
    }
}

/// An interaction that a deletion or an answer ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndedInteraction {
    /// The interaction, whose record stays.
    pub interaction: InteractionId,
    /// Its job, which is gone.
    pub job: JobId,
    /// Its kind.
    pub kind: InteractionKind,
}

/// A person's answer to an interaction.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    /// The kind's or the pipeline's name for what the person chose, if it has one.
    pub outcome: Option<String>,
    /// The answer itself; JSON null for none.
    pub answer: Value,
    /// Who answers, and where.
    pub answerer: Answerer,
    /// What shows it, such as a comment's URL.
    pub source_url: Option<String>,
}

/// What became of an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answered<T> {
    /// It was the first, and it ended the interaction.
    Accepted(T),
    /// The interaction does not take it; nothing changed.
    Refused(AnswerRefusal),
}
