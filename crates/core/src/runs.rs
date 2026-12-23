//! The pipeline engine's state in Postgres (design #952 §8.3): its runs, their frames, the
//! frames' counters, the runs' revisions, the resources they hold, the PR limits, the
//! subjects' ownership and the events pending on an owned subject, and a ninth table beside
//! design §8.3, the runs' recorded results. Only the Control API's review log reads any of them
//! live (`runs/log.rs`): `run_revisions`, with their runs from `pipeline_runs`, and it is empty
//! until the engine writes them. Nothing reads `run_results` live yet.
//!
//! - **The lock.** Every write of [`PgRuns`] runs in a locked transaction of the job queue,
//!   under `JOB_QUEUE_LOCK_KEY`, and stamps its times with the plane's clock the transaction
//!   kept. A public method takes a transaction of its own. Its `_in` form takes the caller's
//!   `LockedTx`, and the caller passes every error to `LockedTx::finish`, which rolls back. A
//!   public read is one read-only snapshot without the lock. The ten forms in
//!   `runs/transaction.rs` read in the caller's locked transaction and see its writes. Every
//!   statement is in `runs/sql.rs`.
//! - **Ids.** Run, frame and resource ids are UUIDv7s. Frame and resource ids are minted here;
//!   [`PgRuns::admit`] mints a run's id, and `PgRuns::admit_in` takes the one its caller mints. A pending event's id, a
//!   revision's and a result's are [`watch::next_id`] of the newest stored one of their kind,
//!   read in the same locked transaction, so each sorts in commit order by id even when the clock
//!   steps back.
//! - **Results.** A finished invocation is recorded as a [`NewResult`], one row per result, kept
//!   as long as its run: its call, status and outcome, the revisions it read and produced, the
//!   resources it made, the facts its built-in reported, and whether its job came late. A
//!   failover adds a row for the attempt it cost. [`PgRuns::latest_reader`] finds the newest
//!   result that read a revision, by the revision's sha256.
//! - **Endings.** A run ends once, with an outcome and by an [`EndedBy`]: its root frame's exit
//!   through [`PgRuns::update_run`], or an engine ending through [`PgRuns::end_by_engine`].
//! - **Revision facts.** A revision is written with its [`RevisionFacts`], which never change:
//!   what produced it, what it judged, the revision it refers to, given by key, and its
//!   document's data kind, with a summary for a `review_result`, a `gate_report` and an
//!   `approval_record`. The reference is looked up in the write's own transaction and ends at the
//!   original of a copy, so a stored one never names a copy.
//! - **Ownership.** A subject's group ([`OwnerKey`]) is owned by at most one run. [`PgRuns::admit`]
//!   inserts a run and grants it the free owner row, raising the row's lease epoch by one; the
//!   row is kept across [`PgRuns::release`], so the epoch only grows.
//! - **The fence.** A [`RunFence`] is a run's ownership fence: the owner key, the run and its
//!   epoch. Every write a run makes carries one, checked in the write's own statement: a fence
//!   the owner row no longer matches is [`PgRunsError::Fenced`], and a row the run may not
//!   write or that is not there is [`PgRunsError::NotFound`]. Either rolls back.
//! - **Resources.** A run writes the resources a frame of it owns, and those its work item
//!   owns, whichever run created them: it moves them to a frame of it, an interaction job or
//!   the work item, and retires them, which deletes their rows. It also moves a resource it
//!   created from an interaction to a frame of it. For no run, `PgRuns::move_item_resource_in`
//!   moves a work item's resource to an interaction of the item, refused while any run owns the
//!   item's key. Writes after a run has ended, the cancel
//!   path's rewind and an interaction's release, are the engine's (#1250, #1253).
//! - **Uninterpreted values.** Held resets, a run's trigger subject and closing value, a frame's
//!   `entered_by`, the call place of a revision and of a result, a result's cause and facts, a
//!   resource and a pending event are JSON the store keeps as it was given. A call place is
//!   compared only as a whole value.
//!
//! The limit check against a group's `max`, ownership yield and hand-back, and pruning are not
//! here.

mod log;
mod sql;
#[cfg_attr(
    not(all(test, feature = "pg-tests")),
    expect(
        dead_code,
        reason = "only the tests read in a caller's transaction until #1253 lands"
    )
)]
mod transaction;
#[cfg(all(test, feature = "pg-tests"))]
mod transaction_test;

use std::time::SystemTime;

use deadpool_postgres::PoolError;
use mintswarm_domain::ids::{AttemptId, IssueNumber, JobId, LeaseEpoch, ProjectId, RunnerId};
use mintswarm_domain::{ArtefactKind, Finding, Severity};
use mintswarm_proto::frontmatter::DataFrontmatter;
use serde_json::{Value, json};
use tokio_postgres::Row;
use tokio_postgres::types::ToSql;
use uuid::Uuid;

use crate::queue::{
    LockedTx, PgJobQueue, PgJobQueueError, Snapshot, StatementError, TxError, TxFailure,
    Unanswered, tx_error,
};
use crate::watch;

pub use log::{LogBody, LogEntry, LogKind, LogPage, LogQuery, ReviewLogReads, StoredDocument};

/// A pipeline run's id, a UUIDv7.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RunId(pub Uuid);

/// A frame's id, a UUIDv7.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FrameId(pub Uuid);

/// A resource's id, a UUIDv7.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ResourceId(pub Uuid);

/// A revision's id, a UUIDv7 that sorts after every revision recorded before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RevisionId(pub Uuid);

/// A result's id, a UUIDv7 that sorts after every result recorded before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ResultId(pub Uuid);

/// The kind of subject a run owns or a limit counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SubjectKind {
    /// A work item, by its issue number.
    WorkItem,
    /// A pull request, by its number.
    Pr,
}

/// What admitted a run, or what a pending event would admit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TriggerKind {
    /// An issue trigger.
    Issue,
    /// A comment trigger.
    Comment,
    /// A pull request trigger.
    Pr,
}

/// An ownership key: a subject and its ownership group, the empty group by default.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct OwnerKey {
    /// The subject's project.
    pub project: ProjectId,
    /// The kind of subject.
    pub kind: SubjectKind,
    /// The subject's number: an issue's or a pull request's.
    pub number: u64,
    /// The ownership group; empty for the default.
    pub group: String,
}

/// A limit's key: a subject and the limit's own group, which is never empty.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LimitKey {
    /// The subject's project.
    pub project: ProjectId,
    /// The kind of subject.
    pub kind: SubjectKind,
    /// The subject's number.
    pub number: u64,
    /// The limit's group.
    pub group: String,
}

/// A run's ownership fence: the owner key it was granted, the run and the lease epoch of the
/// grant. Every write the run makes carries it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RunFence {
    /// The owner key granted.
    pub owner: OwnerKey,
    /// The owning run.
    pub run: RunId,
    /// The epoch of the grant.
    pub epoch: LeaseEpoch,
}

/// A run to admit.
#[derive(Clone, Debug, PartialEq)]
pub struct NewRun {
    /// The work item's project.
    pub project: ProjectId,
    /// The work item's issue.
    pub issue: IssueNumber,
    /// The pipeline's name.
    pub pipeline: String,
    /// The pinned definitions' content digest, 64 lower-case hex characters.
    pub definitions_digest: String,
    /// The compiled program's sha256, 64 lower-case hex characters.
    pub program_sha256: String,
    /// What admitted it.
    pub trigger_kind: TriggerKind,
    /// The trigger's subject, kept as given.
    pub trigger_subject: Value,
    /// The runs it rematched from, oldest first.
    pub lineage: Vec<RunId>,
    /// The run a recovery run originates from.
    pub origin: Option<RunId>,
    /// The runner the run is homed on.
    pub home_runner: Option<RunnerId>,
}

/// How a run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EndedBy {
    /// Its root frame's exit.
    Exit,
    /// An engine ending: a status nothing caught, a stop or a rematch.
    Engine,
}

/// A stored run.
#[derive(Clone, Debug, PartialEq)]
pub struct RunRow {
    /// Its id.
    pub id: RunId,
    /// What it was admitted with.
    pub run: NewRun,
    /// Its final outcome, once ended.
    pub outcome: Option<String>,
    /// When it was admitted.
    pub admitted_at: SystemTime,
    /// When it ended.
    pub ended_at: Option<SystemTime>,
    /// The ending it will end with while active, and who receives what its late jobs make, kept
    /// as given and kept after the end.
    pub closing: Option<Value>,
    /// How it ended, once ended.
    pub ended_by: Option<EndedBy>,
}

/// A frame's status.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrameStatus {
    /// Running.
    Active,
    /// It was left through an exit or by falling off its end, or its resources were handed over,
    /// so that what a late job of it makes goes where they went.
    Left,
    /// It ended with its resources still to be undone, and was neither left nor handed over. Its
    /// valid revisions are invalidated, and the resources it owns stay with it until rewind
    /// chains have undone them.
    Abandoned,
}

/// A frame's state, which a run sets as it goes.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameState {
    /// The current call index.
    pub position: u32,
    /// The current pass, from 1.
    pub pass: u32,
    /// The target position that started each pass after the first, one fewer than `pass`.
    pub pass_targets: Vec<u32>,
    /// Its status.
    pub status: FrameStatus,
    /// The resets held for an `exceeded` chain, kept as given.
    pub held_resets: Option<Value>,
}

/// A frame to insert.
#[derive(Clone, Debug, PartialEq)]
pub struct NewFrame {
    /// The parent frame, a frame of the same run; `None` for the run's root frame.
    pub parent: Option<FrameId>,
    /// The call path of the entering call site.
    pub call_path: String,
    /// The call place, in the parent frame, of the sequence call that entered it, kept as given;
    /// `None` for the root frame, which the table refuses to give one.
    pub entered_by: Option<Value>,
    /// Its first state.
    pub state: FrameState,
}

/// A stored frame.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameRow {
    /// Its id.
    pub id: FrameId,
    /// Its run.
    pub run: RunId,
    /// Its parent frame.
    pub parent: Option<FrameId>,
    /// The call path of the entering call site.
    pub call_path: String,
    /// The call place of the sequence call that entered it; `None` for the root frame.
    pub entered_by: Option<Value>,
    /// Its state.
    pub state: FrameState,
}

/// A frame's guard counter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Counter {
    /// The guarded call.
    pub guarded_call: String,
    /// The `from` of the guard.
    pub from: String,
    /// The count.
    pub count: u32,
}

/// A revision's validity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Validity {
    /// Current.
    Valid,
    /// Replaced by a later revision.
    Superseded,
    /// Made stale by a backward transfer.
    Invalidated,
}

/// The key of a revision within its run.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RevisionKey {
    /// The frame it was recorded in.
    pub frame: FrameId,
    /// The call path of its call site.
    pub call_path: String,
    /// The output's name.
    pub output: String,
    /// The pass, from 1.
    pub pass: u32,
    /// The call place of the call that produced it, kept as given and compared as a whole.
    pub place: Value,
}

/// A revision to record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewRevision {
    /// Its key.
    pub key: RevisionKey,
    /// Its kind.
    pub kind: String,
    /// The sha256 of its content, 64 lower-case hex characters.
    pub sha256: String,
    /// Its validity.
    pub validity: Validity,
}

/// A revision named by its run and key, since a writer knows no id of one not stored yet.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RevisionRef {
    /// Its run.
    pub run: RunId,
    /// Its key within the run.
    pub key: RevisionKey,
}

/// What a round judged: an artefact's kind and sha256, or a pull request's diff and commit.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct JudgedRevision {
    /// The kind judged, such as `plan` or `pr_diff`.
    pub kind: String,
    /// The revision judged: a sha256 or a commit.
    pub revision: String,
}

/// What a produced revision judged.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Judged {
    /// Nothing.
    #[default]
    Nothing,
    /// This revision.
    Revision(JudgedRevision),
    /// What the revision in `responds_to` judged; nothing when there is none.
    AsReferred,
}

/// What is stored of a produced revision's document.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum DocumentFacts {
    /// It has no data kind.
    #[default]
    None,
    /// Its data kind alone, for a document the writer did not open: a data-only kind that has no
    /// summary.
    Kind(ArtefactKind),
    /// Its data, as `mintswarm_rules::frontmatter::read_data_document` reads it. A
    /// `review_result`, a `gate_report` and an `approval_record` are stored with a summary.
    Read(Box<DataFrontmatter>),
}

/// The facts of a revision a job produced.
#[derive(Clone, Debug, PartialEq)]
pub struct ProducedFacts {
    /// The job whose result produced it, an interaction job for a human call.
    pub job: JobId,
    /// The attempt that produced it; `None` for a human call.
    pub attempt: Option<AttemptId>,
    /// Whether the call was made because a review's loop ran out.
    pub at_review_cap: bool,
    /// What it judged. Not read for a `gate_report`, which judged the pull request's diff at its
    /// own commit.
    pub judged: Judged,
    /// The review it responds to.
    pub responds_to: Option<RevisionRef>,
    /// Its document.
    pub document: DocumentFacts,
}

/// The facts recorded with a revision, which never change.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum RevisionFacts {
    /// None.
    #[default]
    Unset,
    /// Those of a revision a job produced.
    Produced(ProducedFacts),
    /// Those of a copy, which no job produces: a sequence's declared output that maps a nested
    /// one. Its data kind and summary are its original's.
    Copy {
        /// The revision copied, itself a copy or not.
        of: RevisionRef,
    },
}

/// A stored revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevisionRow {
    /// Its id.
    pub id: RevisionId,
    /// What was recorded.
    pub revision: NewRevision,
    /// The data kind of its document.
    pub data_kind: Option<ArtefactKind>,
    /// The job that produced it; `None` for a copy.
    pub job: Option<JobId>,
    /// The attempt that produced it; `None` for a human call and a copy.
    pub attempt: Option<AttemptId>,
    /// Whether the producing call was made because a review's loop ran out.
    pub at_review_cap: bool,
    /// What it judged.
    pub judged: Option<JudgedRevision>,
    /// The review it responds to, or the original of a copy; never a copy.
    pub refers_to: Option<RevisionId>,
    /// The values kept of its document, set exactly for a `review_result`, a `gate_report` and an
    /// `approval_record`.
    pub summary: Option<Value>,
    /// When it was recorded.
    pub recorded_at: SystemTime,
}

/// A finished invocation's result to record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewResult {
    /// The frame of the call.
    pub frame: FrameId,
    /// The call path of its call site.
    pub call_path: String,
    /// The pass of its frame, from 1.
    pub pass: u32,
    /// The call place, kept as given.
    pub place: Value,
    /// The job that ran it, an interaction job for a human call.
    pub job: Option<JobId>,
    /// The attempt that ran it; `None` for a human call.
    pub attempt: Option<AttemptId>,
    /// Its status, such as `ok` or `failed`.
    pub status: String,
    /// Its outcome, when it has one.
    pub outcome: Option<String>,
    /// The cause of its status, kept as given.
    pub cause: Option<Value>,
    /// The revisions it read.
    pub read: Vec<RevisionId>,
    /// The revisions it produced.
    pub produced: Vec<RevisionId>,
    /// The resources it made.
    pub made: Vec<ResourceId>,
    /// The facts its built-in reported, such as a pushed head or a committed merge, kept as
    /// given.
    pub facts: Value,
    /// Whether its job came late: it ended after its call was no longer wanted.
    pub late: bool,
}

/// A stored result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultRow {
    /// Its id.
    pub id: ResultId,
    /// Its run.
    pub run: RunId,
    /// What was recorded.
    pub result: NewResult,
    /// When it was recorded.
    pub recorded_at: SystemTime,
}

/// A resource's current owner.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ResourceOwner {
    /// A frame of the run.
    Frame(FrameId),
    /// An interaction job.
    Interaction(JobId),
    /// The run's work item.
    WorkItem,
}

/// A resource effect to record.
#[derive(Clone, Debug, PartialEq)]
pub struct NewResource {
    /// The effect's name.
    pub effect: String,
    /// The resource, kept as given.
    pub resource: Value,
    /// Its first owner.
    pub owner: ResourceOwner,
}

/// A stored resource.
#[derive(Clone, Debug, PartialEq)]
pub struct ResourceRow {
    /// Its id.
    pub id: ResourceId,
    /// The work item's project.
    pub project: ProjectId,
    /// The work item's issue.
    pub issue: IssueNumber,
    /// The run that created it.
    pub run: RunId,
    /// The effect's name.
    pub effect: String,
    /// The resource.
    pub resource: Value,
    /// Its current owner.
    pub owner: ResourceOwner,
    /// When it was created.
    pub created_at: SystemTime,
}

/// A stored owner row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerRow {
    /// The owning run; `None` once released.
    pub run: Option<RunId>,
    /// The epoch of the latest grant.
    pub epoch: LeaseEpoch,
    /// When it was last granted.
    pub granted_at: SystemTime,
}

/// A pending event to record.
#[derive(Clone, Debug, PartialEq)]
pub struct NewPendingEvent {
    /// The pipeline it would admit.
    pub pipeline: String,
    /// Its trigger's kind.
    pub trigger_kind: TriggerKind,
    /// The event, kept as given.
    pub event: Value,
}

/// A stored pending event.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingEvent {
    /// Its id, a UUIDv7 that sorts after every event recorded before it.
    pub id: Uuid,
    /// What was recorded.
    pub event: NewPendingEvent,
    /// When it was recorded.
    pub recorded_at: SystemTime,
}

/// Why a [`PgRuns`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum PgRunsError {
    /// No connection could be taken from the pool.
    #[error("no connection to the runs' database")]
    Pool(#[source] PoolError),
    /// The database refused a statement, or the connection failed.
    #[error("the runs' database failed")]
    Postgres(#[source] tokio_postgres::Error),
    /// The job queue's lock wait ran out; the call can be retried.
    #[error("the job queue's lock was not granted in time")]
    Lock(#[source] tokio_postgres::Error),
    /// The database did not answer a transaction in time, or did not answer its commit, which may
    /// have happened.
    #[error(transparent)]
    Unanswered(Unanswered),
    /// The locked transaction could not begin.
    #[error("the job queue failed")]
    Queue(#[source] PgJobQueueError),
    /// A value does not fit its column, or a stored one is not of its type.
    #[error("a run value is out of range: {0}")]
    OutOfRange(String),
    /// The fence's run does not own its key at its epoch.
    #[error("the run's ownership fence is stale")]
    Fenced,
    /// The row written or retired is not there, or is not the fenced run's to write or retire, or
    /// the run ended already and is ended again or given a closing value, or the revision a new
    /// one refers to is not there.
    #[error(
        "the row written is not there or not the run's, or the revision it refers to is not there"
    )]
    NotFound,
    /// A run owns the work item's key, so an item-scoped write is refused.
    #[error("a run owns the work item's key")]
    ItemOwned,
    /// The owner key given to `admit` is not the run's: another project's, or a work item key
    /// naming another issue.
    #[error("the owner key is not the run's subject")]
    KeyMismatch,
    /// No pending event, revision or result id follows the newest one.
    #[error("cannot make an id that follows the newest one: {0}")]
    Id(String),
}

impl From<TxError> for PgRunsError {
    fn from(error: TxError) -> Self {
        match error {
            TxError::Pool(error) => Self::Pool(error),
            TxError::Postgres(error) => Self::Postgres(error),
            TxError::Lock(error) => Self::Lock(error),
            TxError::Unanswered(error) => Self::Unanswered(error),
            error @ TxError::LogId(_) => Self::Id(error.to_string()),
        }
    }
}

impl TxFailure for PgRunsError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Postgres(error) | Self::Lock(error) => error.code().is_some(),
            Self::Pool(_) | Self::Queue(_) | Self::Unanswered(_) => false,
            Self::OutOfRange(_)
            | Self::Fenced
            | Self::NotFound
            | Self::ItemOwned
            | Self::KeyMismatch
            | Self::Id(_) => true,
        }
    }
}

/// A statement's error as a [`PgRunsError`].
fn pg(error: StatementError) -> PgRunsError {
    tx_error(error).into()
}

/// A value out of its column's range.
fn out_of_range(what: impl Into<String>) -> PgRunsError {
    PgRunsError::OutOfRange(what.into())
}

/// Column `index` of `row`.
fn get<'a, T: tokio_postgres::types::FromSql<'a>>(
    row: &'a Row,
    index: usize,
) -> Result<T, PgRunsError> {
    row.try_get(index).map_err(PgRunsError::Postgres)
}

/// `value` as a `bigint`.
fn bigint(value: u64, what: &str) -> Result<i64, PgRunsError> {
    i64::try_from(value).map_err(|_| out_of_range(format!("{what} {value}")))
}

/// A stored `bigint` as a `u64`.
fn unsigned(value: i64, what: &str) -> Result<u64, PgRunsError> {
    u64::try_from(value).map_err(|_| out_of_range(format!("{what} {value}")))
}

/// `value` as an `integer`.
fn integer(value: u32, what: &str) -> Result<i32, PgRunsError> {
    i32::try_from(value).map_err(|_| out_of_range(format!("{what} {value}")))
}

/// A stored `integer` as a `u32`.
fn natural(value: i32, what: &str) -> Result<u32, PgRunsError> {
    u32::try_from(value).map_err(|_| out_of_range(format!("{what} {value}")))
}

/// JSON as the text a jsonb column is bound with.
fn json_text(value: &Value) -> String {
    value.to_string()
}

/// A jsonb column read as text.
fn json_value(text: &str, what: &str) -> Result<Value, PgRunsError> {
    serde_json::from_str(text).map_err(|_| out_of_range(format!("{what} is not JSON")))
}

/// The stored name of a subject kind.
fn subject_name(kind: SubjectKind) -> &'static str {
    match kind {
        SubjectKind::WorkItem => "work_item",
        SubjectKind::Pr => "pr",
    }
}

/// The subject kind of a stored name.
fn subject_kind(name: &str) -> Result<SubjectKind, PgRunsError> {
    match name {
        "work_item" => Ok(SubjectKind::WorkItem),
        "pr" => Ok(SubjectKind::Pr),
        other => Err(out_of_range(format!("subject kind {other:?}"))),
    }
}

/// The trigger kind's stored name.
fn trigger_name(kind: TriggerKind) -> &'static str {
    match kind {
        TriggerKind::Issue => "issue",
        TriggerKind::Comment => "comment",
        TriggerKind::Pr => "pr",
    }
}

/// The trigger kind of a stored name.
fn trigger_kind(name: &str) -> Result<TriggerKind, PgRunsError> {
    match name {
        "issue" => Ok(TriggerKind::Issue),
        "comment" => Ok(TriggerKind::Comment),
        "pr" => Ok(TriggerKind::Pr),
        other => Err(out_of_range(format!("trigger kind {other:?}"))),
    }
}

/// The stored name of a frame status.
fn status_name(status: FrameStatus) -> &'static str {
    match status {
        FrameStatus::Active => "active",
        FrameStatus::Left => "left",
        FrameStatus::Abandoned => "abandoned",
    }
}

/// The frame status of a stored name.
fn frame_status(name: &str) -> Result<FrameStatus, PgRunsError> {
    match name {
        "active" => Ok(FrameStatus::Active),
        "left" => Ok(FrameStatus::Left),
        "abandoned" => Ok(FrameStatus::Abandoned),
        other => Err(out_of_range(format!("frame status {other:?}"))),
    }
}

/// The stored name of a validity.
fn validity_name(validity: Validity) -> &'static str {
    match validity {
        Validity::Valid => "valid",
        Validity::Superseded => "superseded",
        Validity::Invalidated => "invalidated",
    }
}

/// The validity of a stored name.
fn validity(name: &str) -> Result<Validity, PgRunsError> {
    match name {
        "valid" => Ok(Validity::Valid),
        "superseded" => Ok(Validity::Superseded),
        "invalidated" => Ok(Validity::Invalidated),
        other => Err(out_of_range(format!("validity {other:?}"))),
    }
}

/// A job's id as its `bigint` key.
fn job_key(job: &JobId, what: &str) -> Result<i64, PgRunsError> {
    job.0
        .parse()
        .map_err(|_| out_of_range(format!("{what} {:?}", job.0)))
}

/// The stored name of how a run ended.
fn ended_by_name(ended_by: EndedBy) -> &'static str {
    match ended_by {
        EndedBy::Exit => "exit",
        EndedBy::Engine => "engine",
    }
}

/// How a run ended, by its stored name.
fn ended_by(name: &str) -> Result<EndedBy, PgRunsError> {
    match name {
        "exit" => Ok(EndedBy::Exit),
        "engine" => Ok(EndedBy::Engine),
        other => Err(out_of_range(format!("ended by {other:?}"))),
    }
}

/// An optional jsonb column read as text.
fn json_option(text: Option<String>, what: &str) -> Result<Option<Value>, PgRunsError> {
    text.as_deref()
        .map(|text| json_value(text, what))
        .transpose()
}

/// The data kind of a stored name.
fn data_kind(name: &str) -> Result<ArtefactKind, PgRunsError> {
    ArtefactKind::ALL
        .into_iter()
        .find(|kind| kind.is_data_only() && kind.as_str() == name)
        .ok_or_else(|| out_of_range(format!("data kind {name:?}")))
}

/// Whether revisions of data kind `kind` are stored with a summary.
fn has_summary(kind: ArtefactKind) -> bool {
    matches!(
        kind,
        ArtefactKind::ReviewResult | ArtefactKind::GateReport | ArtefactKind::ApprovalRecord
    )
}

/// The values stored of a document's data, for a kind [`has_summary`] names.
fn summary(data: &DataFrontmatter) -> Option<Value> {
    match data {
        DataFrontmatter::ReviewResult(review) => {
            let count = |severity: Severity| {
                let of = |finding: &&Finding| finding.severity == severity;
                review.findings.iter().filter(of).count()
            };
            Some(json!({
                "verdict": review.verdict,
                "blocker": count(Severity::Blocker),
                "major": count(Severity::Major),
                "minor": count(Severity::Minor),
                "nit": count(Severity::Nit),
            }))
        }
        DataFrontmatter::GateReport(report) => Some(json!({
            "verdict": report.verdict,
            "passed": report.passed,
            "failed": report.failed,
            "skipped": report.skipped,
        })),
        DataFrontmatter::ApprovalRecord(record) => Some(json!({
            "outcome": record.outcome,
            "person": record.person,
        })),
        _ => None,
    }
}

/// Whether `commit` is a full commit id: 40 or 64 lower-case hex characters.
pub(crate) fn is_full_commit(commit: &str) -> bool {
    matches!(commit.len(), 40 | 64)
        && commit
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// A resource owner as its stored kind, frame and interaction job.
fn owner_columns(
    owner: &ResourceOwner,
) -> Result<(&'static str, Option<Uuid>, Option<i64>), PgRunsError> {
    Ok(match owner {
        ResourceOwner::Frame(frame) => ("frame", Some(frame.0), None),
        ResourceOwner::Interaction(job) => {
            ("interaction", None, Some(job_key(job, "interaction job")?))
        }
        ResourceOwner::WorkItem => ("work_item", None, None),
    })
}

/// The resource owner of a stored kind, frame and interaction job.
fn resource_owner(
    kind: &str,
    frame: Option<Uuid>,
    interaction: Option<i64>,
) -> Result<ResourceOwner, PgRunsError> {
    match (kind, frame, interaction) {
        ("frame", Some(frame), None) => Ok(ResourceOwner::Frame(FrameId(frame))),
        ("interaction", None, Some(job)) => Ok(ResourceOwner::Interaction(JobId(job.to_string()))),
        ("work_item", None, None) => Ok(ResourceOwner::WorkItem),
        (other, ..) => Err(out_of_range(format!("resource owner {other:?}"))),
    }
}

/// A frame state's bound columns: position, pass, pass targets, status and held resets.
struct StateColumns {
    position: i32,
    pass: i32,
    pass_targets: Vec<i32>,
    status: &'static str,
    held_resets: Option<String>,
}

impl StateColumns {
    fn of(state: &FrameState) -> Result<Self, PgRunsError> {
        Ok(Self {
            position: integer(state.position, "position")?,
            pass: integer(state.pass, "pass")?,
            pass_targets: state
                .pass_targets
                .iter()
                .map(|target| integer(*target, "pass target"))
                .collect::<Result<_, _>>()?,
            status: status_name(state.status),
            held_resets: state.held_resets.as_ref().map(json_text),
        })
    }
}

/// A subject key's bound columns: project, kind, number and group, `$1` to `$4` of every
/// statement keyed on a subject.
struct KeyColumns<'a> {
    project: &'a str,
    kind: &'static str,
    number: i64,
    group: &'a str,
}

impl<'a> KeyColumns<'a> {
    fn of(
        project: &'a ProjectId,
        kind: SubjectKind,
        number: u64,
        group: &'a str,
    ) -> Result<Self, PgRunsError> {
        Ok(Self {
            project: &project.0,
            kind: subject_name(kind),
            number: bigint(number, "subject number")?,
            group,
        })
    }

    fn owner(key: &'a OwnerKey) -> Result<Self, PgRunsError> {
        Self::of(&key.project, key.kind, key.number, &key.group)
    }

    fn limit(key: &'a LimitKey) -> Result<Self, PgRunsError> {
        if key.group.is_empty() {
            return Err(out_of_range("a limit's group is empty"));
        }
        Self::of(&key.project, key.kind, key.number, &key.group)
    }

    fn params(&self) -> [&(dyn ToSql + Sync); 4] {
        [&self.project, &self.kind, &self.number, &self.group]
    }
}

/// A fence's bound columns, `$1` to `$6` of every fenced write.
struct FenceColumns<'a> {
    key: KeyColumns<'a>,
    run: Uuid,
    epoch: i64,
}

impl<'a> FenceColumns<'a> {
    fn of(fence: &'a RunFence) -> Result<Self, PgRunsError> {
        Ok(Self {
            key: KeyColumns::owner(&fence.owner)?,
            run: fence.run.0,
            epoch: bigint(fence.epoch.0, "lease epoch")?,
        })
    }

    /// The fence's parameters followed by `rest`.
    fn with<'p>(&'p self, rest: &[&'p (dyn ToSql + Sync)]) -> Vec<&'p (dyn ToSql + Sync)> {
        let mut params: Vec<&(dyn ToSql + Sync)> = self.key.params().to_vec();
        params.push(&self.run);
        params.push(&self.epoch);
        params.extend_from_slice(rest);
        params
    }
}

/// A revision key's `pass` and `place` beside the fields bound as they are.
struct KeyOf<'a> {
    run: Uuid,
    key: &'a RevisionKey,
    pass: i32,
    place: String,
}

/// A revision's facts as its columns, checked before the write's own first statement. What comes
/// from the revision referred to is filled in by [`FactColumns::take_over`].
#[derive(Default)]
struct FactColumns<'a> {
    data_kind: Option<String>,
    job: Option<i64>,
    attempt: Option<&'a str>,
    at_review_cap: bool,
    judged_kind: Option<String>,
    judged_revision: Option<String>,
    summary: Option<String>,
    /// The revision referred to, to look up.
    reference: Option<KeyOf<'a>>,
    /// Whether the judged revision is the referred one's.
    judged_as_referred: bool,
    /// Whether the data kind and the summary are the referred one's.
    copy: bool,
}

impl<'a> FactColumns<'a> {
    fn of(facts: &'a RevisionFacts) -> Result<Self, PgRunsError> {
        match facts {
            RevisionFacts::Unset => Ok(Self::default()),
            RevisionFacts::Copy { of } => Ok(Self {
                reference: Some(KeyOf::of(of)?),
                copy: true,
                ..Self::default()
            }),
            RevisionFacts::Produced(facts) => Self::produced(facts),
        }
    }

    fn produced(facts: &'a ProducedFacts) -> Result<Self, PgRunsError> {
        let mut columns = Self {
            job: Some(job_key(&facts.job, "job")?),
            attempt: facts.attempt.as_ref().map(|attempt| attempt.0.as_str()),
            at_review_cap: facts.at_review_cap,
            reference: facts.responds_to.as_ref().map(KeyOf::of).transpose()?,
            ..Self::default()
        };
        match &facts.document {
            DocumentFacts::None => {}
            DocumentFacts::Kind(kind) if kind.is_data_only() && !has_summary(*kind) => {
                columns.data_kind = Some(kind.as_str().to_owned());
            }
            DocumentFacts::Kind(kind) if kind.is_data_only() => {
                return Err(out_of_range(format!(
                    "a {} document without its data",
                    kind.as_str()
                )));
            }
            DocumentFacts::Kind(kind) => {
                return Err(out_of_range(format!("data kind {:?}", kind.as_str())));
            }
            DocumentFacts::Read(data) => {
                columns.data_kind = Some(data.kind().as_str().to_owned());
                columns.summary = summary(data).as_ref().map(json_text);
            }
        }
        if let DocumentFacts::Read(data) = &facts.document
            && let DataFrontmatter::GateReport(report) = data.as_ref()
        {
            if is_full_commit(&report.commit) {
                columns.judged_kind = Some("pr_diff".to_owned());
                columns.judged_revision = Some(report.commit.clone());
            }
            return Ok(columns);
        }
        match &facts.judged {
            Judged::Nothing => {}
            Judged::Revision(judged) => {
                columns.judged_kind = Some(judged.kind.clone());
                columns.judged_revision = Some(judged.revision.clone());
            }
            Judged::AsReferred => columns.judged_as_referred = true,
        }
        Ok(columns)
    }

    /// Takes over what comes from the revision referred to, a row of `REFERRED_REVISION`, and
    /// gives its id.
    fn take_over(&mut self, row: &Row) -> Result<Uuid, PgRunsError> {
        if self.copy {
            self.data_kind = get(row, 1)?;
            self.summary = get(row, 2)?;
        }
        if self.judged_as_referred {
            self.judged_kind = get(row, 3)?;
            self.judged_revision = get(row, 4)?;
        }
        get(row, 0)
    }
}

impl<'a> KeyOf<'a> {
    fn of(reference: &'a RevisionRef) -> Result<Self, PgRunsError> {
        Ok(Self {
            run: reference.run.0,
            key: &reference.key,
            pass: integer(reference.key.pass, "pass")?,
            place: json_text(&reference.key.place),
        })
    }
}

/// Runs the fenced write `text` in `tx`: [`PgRunsError::Fenced`] when the owner did not match,
/// [`PgRunsError::NotFound`] when the target was not found or not written.
async fn fenced(
    tx: &LockedTx,
    text: &str,
    params: &[&(dyn ToSql + Sync)],
) -> Result<(), PgRunsError> {
    let row = tx.query_one(text, params).await?;
    let owner: bool = get(&row, 0)?;
    let target: bool = get(&row, 1)?;
    let written: bool = get(&row, 2)?;
    if !owner {
        Err(PgRunsError::Fenced)
    } else if target && written {
        Ok(())
    } else {
        Err(PgRunsError::NotFound)
    }
}

/// A stored frame.
fn frame_row(row: &Row) -> Result<FrameRow, PgRunsError> {
    let held: Option<String> = get(row, 8)?;
    Ok(FrameRow {
        id: FrameId(get(row, 0)?),
        run: RunId(get(row, 1)?),
        parent: get::<Option<Uuid>>(row, 2)?.map(FrameId),
        call_path: get(row, 3)?,
        entered_by: json_option(get(row, 9)?, "entered by")?,
        state: FrameState {
            position: natural(get(row, 4)?, "position")?,
            pass: natural(get(row, 5)?, "pass")?,
            pass_targets: get::<Vec<i32>>(row, 6)?
                .into_iter()
                .map(|target| natural(target, "pass target"))
                .collect::<Result<_, _>>()?,
            status: frame_status(get(row, 7)?)?,
            held_resets: held
                .as_deref()
                .map(|text| json_value(text, "held resets"))
                .transpose()?,
        },
    })
}

/// A stored revision.
fn revision_row(row: &Row) -> Result<RevisionRow, PgRunsError> {
    let data: Option<String> = get(row, 9)?;
    let judged_kind: Option<String> = get(row, 13)?;
    let judged_revision: Option<String> = get(row, 14)?;
    let summary: Option<String> = get(row, 16)?;
    let place: String = get(row, 17)?;
    Ok(RevisionRow {
        id: RevisionId(get(row, 8)?),
        revision: NewRevision {
            key: RevisionKey {
                frame: FrameId(get(row, 0)?),
                call_path: get(row, 1)?,
                output: get(row, 2)?,
                pass: natural(get(row, 3)?, "pass")?,
                place: json_value(&place, "revision place")?,
            },
            kind: get(row, 4)?,
            sha256: get(row, 5)?,
            validity: validity(get(row, 6)?)?,
        },
        data_kind: data.as_deref().map(data_kind).transpose()?,
        job: get::<Option<i64>>(row, 10)?.map(|job| JobId(job.to_string())),
        attempt: get::<Option<String>>(row, 11)?.map(AttemptId),
        at_review_cap: get(row, 12)?,
        judged: judged_kind
            .zip(judged_revision)
            .map(|(kind, revision)| JudgedRevision { kind, revision }),
        refers_to: get::<Option<Uuid>>(row, 15)?.map(RevisionId),
        summary: summary
            .as_deref()
            .map(|text| json_value(text, "summary"))
            .transpose()?,
        recorded_at: get(row, 7)?,
    })
}

/// A stored run.
fn run_row(row: &Row) -> Result<RunRow, PgRunsError> {
    let issue: i64 = get(row, 2)?;
    let subject: String = get(row, 7)?;
    Ok(RunRow {
        id: RunId(get(row, 0)?),
        run: NewRun {
            project: ProjectId(get(row, 1)?),
            issue: IssueNumber(unsigned(issue, "issue")?),
            pipeline: get(row, 3)?,
            definitions_digest: get(row, 4)?,
            program_sha256: get(row, 5)?,
            trigger_kind: trigger_kind(get(row, 6)?)?,
            trigger_subject: json_value(&subject, "trigger subject")?,
            lineage: get::<Vec<Uuid>>(row, 8)?.into_iter().map(RunId).collect(),
            origin: get::<Option<Uuid>>(row, 9)?.map(RunId),
            home_runner: get::<Option<String>>(row, 10)?.map(RunnerId),
        },
        outcome: get(row, 11)?,
        admitted_at: get(row, 12)?,
        ended_at: get(row, 13)?,
        closing: json_option(get(row, 14)?, "closing value")?,
        ended_by: get::<Option<&str>>(row, 15)?.map(ended_by).transpose()?,
    })
}

/// A stored result.
fn result_row(row: &Row) -> Result<ResultRow, PgRunsError> {
    let place: String = get(row, 5)?;
    let facts: String = get(row, 14)?;
    Ok(ResultRow {
        id: ResultId(get(row, 0)?),
        run: RunId(get(row, 1)?),
        result: NewResult {
            frame: FrameId(get(row, 2)?),
            call_path: get(row, 3)?,
            pass: natural(get(row, 4)?, "pass")?,
            place: json_value(&place, "result place")?,
            job: get::<Option<i64>>(row, 6)?.map(|job| JobId(job.to_string())),
            attempt: get::<Option<String>>(row, 7)?.map(AttemptId),
            status: get(row, 8)?,
            outcome: get(row, 9)?,
            cause: json_option(get(row, 10)?, "cause")?,
            read: get::<Vec<Uuid>>(row, 11)?
                .into_iter()
                .map(RevisionId)
                .collect(),
            produced: get::<Vec<Uuid>>(row, 12)?
                .into_iter()
                .map(RevisionId)
                .collect(),
            made: get::<Vec<Uuid>>(row, 13)?
                .into_iter()
                .map(ResourceId)
                .collect(),
            facts: json_value(&facts, "result facts")?,
            late: get(row, 15)?,
        },
        recorded_at: get(row, 16)?,
    })
}

/// A stored owner row.
fn owner_row(row: &Row) -> Result<OwnerRow, PgRunsError> {
    let epoch: i64 = get(row, 1)?;
    Ok(OwnerRow {
        run: get::<Option<Uuid>>(row, 0)?.map(RunId),
        epoch: LeaseEpoch(unsigned(epoch, "lease epoch")?),
        granted_at: get(row, 2)?,
    })
}

/// A stored counter.
fn counter_row(row: &Row) -> Result<Counter, PgRunsError> {
    Ok(Counter {
        guarded_call: get(row, 0)?,
        from: get(row, 1)?,
        count: natural(get(row, 2)?, "count")?,
    })
}

/// A stored resource of the work item of `project` and `issue`.
fn resource_row(
    row: &Row,
    project: &ProjectId,
    issue: &IssueNumber,
) -> Result<ResourceRow, PgRunsError> {
    let value: String = get(row, 3)?;
    let kind: String = get(row, 4)?;
    Ok(ResourceRow {
        id: ResourceId(get(row, 0)?),
        project: project.clone(),
        issue: issue.clone(),
        run: RunId(get(row, 1)?),
        effect: get(row, 2)?,
        resource: json_value(&value, "resource")?,
        owner: resource_owner(&kind, get(row, 5)?, get(row, 6)?)?,
        created_at: get(row, 7)?,
    })
}

/// The engine's state in Postgres, written under the job queue's lock. Every statement is in
/// `runs/sql.rs`.
#[derive(Clone, Debug)]
pub struct PgRuns {
    queue: PgJobQueue,
}

impl PgRuns {
    /// The engine's state in the database of `queue`, written in its locked transactions.
    pub fn new(queue: PgJobQueue) -> Self {
        Self { queue }
    }

    /// Runs `body` in one locked transaction of the queue.
    async fn locked<T>(
        &self,
        body: impl AsyncFnOnce(&LockedTx) -> Result<T, PgRunsError>,
    ) -> Result<T, PgRunsError> {
        let tx = self
            .queue
            .begin_locked()
            .await
            .map_err(PgRunsError::Queue)?;
        let result = body(&tx).await;
        tx.finish(result).await
    }

    /// Runs `body` in one read-only snapshot without the lock.
    async fn snapshot<T>(
        &self,
        body: impl AsyncFnOnce(&Snapshot) -> Result<T, PgRunsError>,
    ) -> Result<T, PgRunsError> {
        let snapshot = self.queue.begin_snapshot().await?;
        let result = body(&snapshot).await;
        snapshot.end(result).await
    }

    /// Admits `run` under ownership key `owner`, whose project must be the run's, and whose
    /// number must be the run's issue when it is a work item key ([`PgRunsError::KeyMismatch`]
    /// otherwise, with nothing written). In one locked transaction it inserts the run, grants
    /// it the owner row, at epoch 1 for a new row or the kept row's epoch raised by one, and
    /// raises the admitted runs of `limit` by one when given. Returns the run's id and fence, or `None` with nothing written when another run
    /// owns the key.
    pub async fn admit(
        &self,
        run: &NewRun,
        owner: &OwnerKey,
        limit: Option<&LimitKey>,
    ) -> Result<Option<(RunId, RunFence)>, PgRunsError> {
        let id = RunId(Uuid::now_v7());
        self.locked(async |tx| Self::admit_in(tx, id, run, owner, limit).await)
            .await
    }

    /// [`PgRuns::admit`] in the caller's `tx`, inserting the run under `id`, a UUIDv7 the caller
    /// mints. `None` means that nothing of the admission was
    /// written; what the caller wrote before it stays, so a caller that needs the run turns
    /// `None` into an error.
    pub(crate) async fn admit_in(
        tx: &LockedTx,
        id: RunId,
        run: &NewRun,
        owner: &OwnerKey,
        limit: Option<&LimitKey>,
    ) -> Result<Option<(RunId, RunFence)>, PgRunsError> {
        if run.project != owner.project
            || (owner.kind == SubjectKind::WorkItem && owner.number != run.issue.0)
        {
            return Err(PgRunsError::KeyMismatch);
        }
        let key = KeyColumns::owner(owner)?;
        let limit = limit.map(KeyColumns::limit).transpose()?;
        let id = id.0;
        let issue = bigint(run.issue.0, "issue")?;
        let trigger_kind = trigger_name(run.trigger_kind);
        let subject = json_text(&run.trigger_subject);
        let lineage: Vec<Uuid> = run.lineage.iter().map(|run| run.0).collect();
        let origin = run.origin.map(|run| run.0);
        let home = run.home_runner.as_ref().map(|runner| runner.0.as_str());
        let [project, kind, number, group] = key.params();
        let inserted = tx
            .query_opt(
                sql::INSERT_RUN,
                &[
                    project,
                    kind,
                    number,
                    group,
                    &id,
                    &issue,
                    &run.pipeline,
                    &run.definitions_digest,
                    &run.program_sha256,
                    &trigger_kind,
                    &subject,
                    &lineage,
                    &origin,
                    &home,
                ],
            )
            .await?;
        if inserted.is_none() {
            return Ok(None);
        }
        let granted = tx
            .query_one(sql::GRANT, &[project, kind, number, group, &id])
            .await?;
        let epoch: i64 = get(&granted, 0)?;
        if let Some(limit) = &limit {
            tx.execute(sql::RAISE_LIMIT, &limit.params()).await?;
        }
        Ok(Some((
            RunId(id),
            RunFence {
                owner: owner.clone(),
                run: RunId(id),
                epoch: LeaseEpoch(unsigned(epoch, "lease epoch")?),
            },
        )))
    }

    /// Releases the ownership `fence` holds; the owner row keeps its epoch.
    pub async fn release(&self, fence: &RunFence) -> Result<(), PgRunsError> {
        self.locked(async |tx| Self::release_in(tx, fence).await)
            .await
    }

    /// [`PgRuns::release`] in the caller's `tx`.
    pub(crate) async fn release_in(tx: &LockedTx, fence: &RunFence) -> Result<(), PgRunsError> {
        let columns = FenceColumns::of(fence)?;
        fenced(tx, sql::RELEASE, &columns.with(&[])).await
    }

    /// The owner row of `key`, or `None` when it was never granted.
    pub async fn owner(&self, key: &OwnerKey) -> Result<Option<OwnerRow>, PgRunsError> {
        let key = KeyColumns::owner(key)?;
        self.snapshot(async |snapshot| {
            snapshot
                .client()
                .query_opt(sql::OWNER, &key.params())
                .await
                .map_err(pg)?
                .as_ref()
                .map(owner_row)
                .transpose()
        })
        .await
    }

    /// Sets the fenced run's home runner to `home_runner` and, given an `outcome`, ends it as its
    /// root frame's exit ([`EndedBy::Exit`]). An ended run's outcome, ending and end time are
    /// final: ending it again is [`PgRunsError::NotFound`] and changes nothing.
    pub async fn update_run(
        &self,
        fence: &RunFence,
        home_runner: Option<&RunnerId>,
        outcome: Option<&str>,
    ) -> Result<(), PgRunsError> {
        self.locked(async |tx| Self::update_run_in(tx, fence, home_runner, outcome).await)
            .await
    }

    /// [`PgRuns::update_run`] in the caller's `tx`.
    pub(crate) async fn update_run_in(
        tx: &LockedTx,
        fence: &RunFence,
        home_runner: Option<&RunnerId>,
        outcome: Option<&str>,
    ) -> Result<(), PgRunsError> {
        Self::write_run(tx, fence, home_runner, outcome, EndedBy::Exit).await
    }

    /// Sets the fenced run's home runner to `home_runner` and ends it with `outcome` as an
    /// engine ending, not its root frame's exit. Ending an ended run is
    /// [`PgRunsError::NotFound`] and changes nothing, as for [`PgRuns::update_run`].
    pub async fn end_by_engine(
        &self,
        fence: &RunFence,
        home_runner: Option<&RunnerId>,
        outcome: &str,
    ) -> Result<(), PgRunsError> {
        self.locked(async |tx| Self::end_by_engine_in(tx, fence, home_runner, outcome).await)
            .await
    }

    /// [`PgRuns::end_by_engine`] in the caller's `tx`.
    pub(crate) async fn end_by_engine_in(
        tx: &LockedTx,
        fence: &RunFence,
        home_runner: Option<&RunnerId>,
        outcome: &str,
    ) -> Result<(), PgRunsError> {
        Self::write_run(tx, fence, home_runner, Some(outcome), EndedBy::Engine).await
    }

    /// Sets the fenced run's home runner and, given an `outcome`, ends it by `ending`.
    async fn write_run(
        tx: &LockedTx,
        fence: &RunFence,
        home_runner: Option<&RunnerId>,
        outcome: Option<&str>,
        ending: EndedBy,
    ) -> Result<(), PgRunsError> {
        let columns = FenceColumns::of(fence)?;
        let home = home_runner.map(|runner| runner.0.as_str());
        let ending = ended_by_name(ending);
        fenced(
            tx,
            sql::UPDATE_RUN,
            &columns.with(&[&home, &outcome, &ending]),
        )
        .await
    }

    /// Sets the closing value of the fenced run to `closing`, or clears it, while the run is
    /// active. An ended run is [`PgRunsError::NotFound`] and keeps the value it had.
    pub async fn set_closing(
        &self,
        fence: &RunFence,
        closing: Option<&Value>,
    ) -> Result<(), PgRunsError> {
        self.locked(async |tx| Self::set_closing_in(tx, fence, closing).await)
            .await
    }

    /// [`PgRuns::set_closing`] in the caller's `tx`.
    pub(crate) async fn set_closing_in(
        tx: &LockedTx,
        fence: &RunFence,
        closing: Option<&Value>,
    ) -> Result<(), PgRunsError> {
        let columns = FenceColumns::of(fence)?;
        let closing = closing.map(json_text);
        fenced(tx, sql::SET_CLOSING, &columns.with(&[&closing])).await
    }

    /// Run `run`, or `None` when there is none.
    pub async fn run(&self, run: RunId) -> Result<Option<RunRow>, PgRunsError> {
        self.snapshot(async |snapshot| {
            snapshot
                .client()
                .query_opt(sql::RUN, &[&run.0])
                .await
                .map_err(pg)?
                .as_ref()
                .map(run_row)
                .transpose()
        })
        .await
    }

    /// Inserts `frame` into the fenced run; its parent must be a frame of the run.
    pub async fn insert_frame(
        &self,
        fence: &RunFence,
        frame: &NewFrame,
    ) -> Result<FrameId, PgRunsError> {
        self.locked(async |tx| Self::insert_frame_in(tx, fence, frame).await)
            .await
    }

    /// [`PgRuns::insert_frame`] in the caller's `tx`.
    pub(crate) async fn insert_frame_in(
        tx: &LockedTx,
        fence: &RunFence,
        frame: &NewFrame,
    ) -> Result<FrameId, PgRunsError> {
        let columns = FenceColumns::of(fence)?;
        let state = StateColumns::of(&frame.state)?;
        let id = Uuid::now_v7();
        let parent = frame.parent.map(|parent| parent.0);
        let entered_by = frame.entered_by.as_ref().map(json_text);
        fenced(
            tx,
            sql::INSERT_FRAME,
            &columns.with(&[
                &id,
                &parent,
                &frame.call_path,
                &state.position,
                &state.pass,
                &state.pass_targets,
                &state.status,
                &state.held_resets,
                &entered_by,
            ]),
        )
        .await?;
        Ok(FrameId(id))
    }

    /// Sets the state of `frame`, a frame of the fenced run.
    pub async fn update_frame(
        &self,
        fence: &RunFence,
        frame: FrameId,
        state: &FrameState,
    ) -> Result<(), PgRunsError> {
        self.locked(async |tx| Self::update_frame_in(tx, fence, frame, state).await)
            .await
    }

    /// [`PgRuns::update_frame`] in the caller's `tx`.
    pub(crate) async fn update_frame_in(
        tx: &LockedTx,
        fence: &RunFence,
        frame: FrameId,
        state: &FrameState,
    ) -> Result<(), PgRunsError> {
        let columns = FenceColumns::of(fence)?;
        let state = StateColumns::of(state)?;
        fenced(
            tx,
            sql::UPDATE_FRAME,
            &columns.with(&[
                &frame.0,
                &state.position,
                &state.pass,
                &state.pass_targets,
                &state.status,
                &state.held_resets,
            ]),
        )
        .await
    }

    /// The frames of `run`, by id.
    pub async fn frames(&self, run: RunId) -> Result<Vec<FrameRow>, PgRunsError> {
        self.snapshot(async |snapshot| {
            snapshot
                .client()
                .query(sql::FRAMES, &[&run.0])
                .await
                .map_err(pg)?
                .iter()
                .map(frame_row)
                .collect()
        })
        .await
    }

    /// Sets the counter of `frame`, a frame of the fenced run, for `guarded_call` and `from` to
    /// `count`.
    pub async fn set_counter(
        &self,
        fence: &RunFence,
        frame: FrameId,
        guarded_call: &str,
        from: &str,
        count: u32,
    ) -> Result<(), PgRunsError> {
        self.locked(async |tx| {
            Self::set_counter_in(tx, fence, frame, guarded_call, from, count).await
        })
        .await
    }

    /// [`PgRuns::set_counter`] in the caller's `tx`.
    pub(crate) async fn set_counter_in(
        tx: &LockedTx,
        fence: &RunFence,
        frame: FrameId,
        guarded_call: &str,
        from: &str,
        count: u32,
    ) -> Result<(), PgRunsError> {
        let columns = FenceColumns::of(fence)?;
        let count = integer(count, "count")?;
        fenced(
            tx,
            sql::SET_COUNTER,
            &columns.with(&[&frame.0, &guarded_call, &from, &count]),
        )
        .await
    }

    /// The counters of `frame`, by guarded call and then `from`; a missing one is zero.
    pub async fn counters(&self, frame: FrameId) -> Result<Vec<Counter>, PgRunsError> {
        self.snapshot(async |snapshot| {
            snapshot
                .client()
                .query(sql::COUNTERS, &[&frame.0])
                .await
                .map_err(pg)?
                .iter()
                .map(counter_row)
                .collect()
        })
        .await
    }

    /// Records `revision` of the fenced run, in a frame of it, with its `facts`, and returns its
    /// id.
    ///
    /// Facts that cannot be stored are [`PgRunsError::OutOfRange`] before the write's own first
    /// statement: a job id that is no `bigint`, and a [`DocumentFacts::Kind`] that is not
    /// data-only or that needs a summary. A stale fence is [`PgRunsError::Fenced`] even when the
    /// frame or the revision referred to is missing too; under a current one either is
    /// [`PgRunsError::NotFound`]. Nothing is written in any of these cases.
    pub async fn insert_revision(
        &self,
        fence: &RunFence,
        revision: &NewRevision,
        facts: &RevisionFacts,
    ) -> Result<RevisionId, PgRunsError> {
        self.locked(async |tx| Self::insert_revision_in(tx, fence, revision, facts).await)
            .await
    }

    /// [`PgRuns::insert_revision`] in the caller's `tx`.
    pub(crate) async fn insert_revision_in(
        tx: &LockedTx,
        fence: &RunFence,
        revision: &NewRevision,
        facts: &RevisionFacts,
    ) -> Result<RevisionId, PgRunsError> {
        let columns = FenceColumns::of(fence)?;
        let mut facts = FactColumns::of(facts)?;
        let key = &revision.key;
        let pass = integer(key.pass, "pass")?;
        let place = json_text(&key.place);
        let validity = validity_name(revision.validity);
        let newest = tx
            .query_opt(sql::NEWEST_REVISION, &[])
            .await?
            .map(|row| get::<Uuid>(&row, 0))
            .transpose()?;
        let id = watch::next_id(newest).map_err(|error| PgRunsError::Id(error.to_string()))?;
        let referred = match &facts.reference {
            Some(KeyOf {
                run,
                key,
                pass,
                place,
            }) => {
                tx.query_opt(
                    sql::REFERRED_REVISION,
                    &[run, &key.frame.0, &key.call_path, &key.output, pass, place],
                )
                .await?
            }
            None => None,
        };
        let found = facts.reference.is_none() || referred.is_some();
        let refers_to = referred
            .as_ref()
            .map(|row| facts.take_over(row))
            .transpose()?;
        fenced(
            tx,
            sql::INSERT_REVISION,
            &columns.with(&[
                &key.frame.0,
                &key.call_path,
                &key.output,
                &pass,
                &revision.kind,
                &revision.sha256,
                &validity,
                &id,
                &found,
                &facts.data_kind,
                &facts.job,
                &facts.attempt,
                &facts.at_review_cap,
                &facts.judged_kind,
                &facts.judged_revision,
                &refers_to,
                &facts.summary,
                &place,
            ]),
        )
        .await?;
        Ok(RevisionId(id))
    }

    /// Sets the validity of the fenced run's revision `key`.
    pub async fn set_validity(
        &self,
        fence: &RunFence,
        key: &RevisionKey,
        validity: Validity,
    ) -> Result<(), PgRunsError> {
        self.locked(async |tx| Self::set_validity_in(tx, fence, key, validity).await)
            .await
    }

    /// [`PgRuns::set_validity`] in the caller's `tx`.
    pub(crate) async fn set_validity_in(
        tx: &LockedTx,
        fence: &RunFence,
        key: &RevisionKey,
        validity: Validity,
    ) -> Result<(), PgRunsError> {
        let columns = FenceColumns::of(fence)?;
        let pass = integer(key.pass, "pass")?;
        let place = json_text(&key.place);
        let validity = validity_name(validity);
        fenced(
            tx,
            sql::SET_VALIDITY,
            &columns.with(&[
                &key.frame.0,
                &key.call_path,
                &key.output,
                &pass,
                &validity,
                &place,
            ]),
        )
        .await
    }

    /// The revisions of `run`, by frame, call path, output, pass and place.
    pub async fn revisions(&self, run: RunId) -> Result<Vec<RevisionRow>, PgRunsError> {
        self.snapshot(async |snapshot| {
            snapshot
                .client()
                .query(sql::REVISIONS, &[&run.0])
                .await
                .map_err(pg)?
                .iter()
                .map(revision_row)
                .collect()
        })
        .await
    }

    /// Records `result` of the fenced run, in a frame of it, and returns its id. A job id that is
    /// no `bigint` is [`PgRunsError::OutOfRange`], and a frame that is not the run's
    /// [`PgRunsError::NotFound`]; nothing is written then.
    pub async fn insert_result(
        &self,
        fence: &RunFence,
        result: &NewResult,
    ) -> Result<ResultId, PgRunsError> {
        self.locked(async |tx| Self::insert_result_in(tx, fence, result).await)
            .await
    }

    /// [`PgRuns::insert_result`] in the caller's `tx`.
    pub(crate) async fn insert_result_in(
        tx: &LockedTx,
        fence: &RunFence,
        result: &NewResult,
    ) -> Result<ResultId, PgRunsError> {
        let columns = FenceColumns::of(fence)?;
        let pass = integer(result.pass, "pass")?;
        let place = json_text(&result.place);
        let job = result
            .job
            .as_ref()
            .map(|job| job_key(job, "job"))
            .transpose()?;
        let attempt = result.attempt.as_ref().map(|attempt| attempt.0.as_str());
        let cause = result.cause.as_ref().map(json_text);
        let read: Vec<Uuid> = result.read.iter().map(|id| id.0).collect();
        let produced: Vec<Uuid> = result.produced.iter().map(|id| id.0).collect();
        let made: Vec<Uuid> = result.made.iter().map(|id| id.0).collect();
        let facts = json_text(&result.facts);
        let newest = tx
            .query_opt(sql::NEWEST_RESULT, &[])
            .await?
            .map(|row| get::<Uuid>(&row, 0))
            .transpose()?;
        let id = watch::next_id(newest).map_err(|error| PgRunsError::Id(error.to_string()))?;
        fenced(
            tx,
            sql::INSERT_RESULT,
            &columns.with(&[
                &id,
                &result.frame.0,
                &result.call_path,
                &pass,
                &place,
                &job,
                &attempt,
                &result.status,
                &result.outcome,
                &cause,
                &read,
                &produced,
                &made,
                &facts,
                &result.late,
            ]),
        )
        .await?;
        Ok(ResultId(id))
    }

    /// The results of `run`, in commit order by id.
    pub async fn results(&self, run: RunId) -> Result<Vec<ResultRow>, PgRunsError> {
        self.snapshot(async |snapshot| {
            snapshot
                .client()
                .query(sql::RESULTS, &[&run.0])
                .await
                .map_err(pg)?
                .iter()
                .map(result_row)
                .collect()
        })
        .await
    }

    /// The newest result of a run of the work item of `project` and `issue` that read a revision
    /// of that work item with `sha256`, or `None` when there is none.
    pub async fn latest_reader(
        &self,
        project: &ProjectId,
        issue: IssueNumber,
        sha256: &str,
    ) -> Result<Option<ResultRow>, PgRunsError> {
        let number = bigint(issue.0, "issue")?;
        self.snapshot(async |snapshot| {
            snapshot
                .client()
                .query_opt(sql::LATEST_READER, &[&project.0, &number, &sha256])
                .await
                .map_err(pg)?
                .as_ref()
                .map(result_row)
                .transpose()
        })
        .await
    }

    /// Records `resource` of the fenced run on its work item; a frame owner must be a frame of
    /// the run.
    pub async fn insert_resource(
        &self,
        fence: &RunFence,
        resource: &NewResource,
    ) -> Result<ResourceId, PgRunsError> {
        self.locked(async |tx| Self::insert_resource_in(tx, fence, resource).await)
            .await
    }

    /// [`PgRuns::insert_resource`] in the caller's `tx`.
    pub(crate) async fn insert_resource_in(
        tx: &LockedTx,
        fence: &RunFence,
        resource: &NewResource,
    ) -> Result<ResourceId, PgRunsError> {
        let columns = FenceColumns::of(fence)?;
        let (kind, frame, interaction) = owner_columns(&resource.owner)?;
        let value = json_text(&resource.resource);
        let id = Uuid::now_v7();
        fenced(
            tx,
            sql::INSERT_RESOURCE,
            &columns.with(&[&id, &resource.effect, &value, &kind, &frame, &interaction]),
        )
        .await?;
        Ok(ResourceId(id))
    }

    /// Moves `resource` to `owner`, when a frame of the fenced run or the run's work item owns
    /// it; a frame owner must be a frame of the run. A resource that an interaction owns moves
    /// only to a frame of the run, and only when the run created it. That move has two limits:
    ///
    /// - The store does not check the interaction. The caller makes the move in the transaction
    ///   that ends or deletes it, since one that is still open would lose its resource.
    /// - A work item's resource that another run created can be given to an interaction, but the
    ///   run that gave it cannot take it back.
    pub async fn move_resource(
        &self,
        fence: &RunFence,
        resource: ResourceId,
        owner: &ResourceOwner,
    ) -> Result<(), PgRunsError> {
        self.locked(async |tx| Self::move_resource_in(tx, fence, resource, owner).await)
            .await
    }

    /// [`PgRuns::move_resource`] in the caller's `tx`.
    pub(crate) async fn move_resource_in(
        tx: &LockedTx,
        fence: &RunFence,
        resource: ResourceId,
        owner: &ResourceOwner,
    ) -> Result<(), PgRunsError> {
        let columns = FenceColumns::of(fence)?;
        let (kind, frame, interaction) = owner_columns(owner)?;
        fenced(
            tx,
            sql::MOVE_RESOURCE,
            &columns.with(&[&resource.0, &kind, &frame, &interaction]),
        )
        .await
    }

    /// Moves `resource`, which the work item of `project` and `issue` owns, to the live
    /// interaction job `interaction` of the same work item, for no run: the move of an
    /// escalation that entry plans. It writes only while no run owns the item's key, in any
    /// group, and answers [`PgRunsError::ItemOwned`] otherwise; a resource the work item does not
    /// own, and a job that is not a live interaction of the item, are [`PgRunsError::NotFound`].
    /// Either writes nothing.
    pub(crate) async fn move_item_resource_in(
        tx: &LockedTx,
        project: &ProjectId,
        issue: &IssueNumber,
        resource: ResourceId,
        interaction: &JobId,
    ) -> Result<(), PgRunsError> {
        let number = bigint(issue.0, "issue")?;
        let job = job_key(interaction, "interaction job")?;
        let row = tx
            .query_one(
                sql::MOVE_ITEM_RESOURCE,
                &[&project.0, &number, &resource.0, &job],
            )
            .await?;
        let owned: bool = get(&row, 0)?;
        let target: bool = get(&row, 1)?;
        let written: bool = get(&row, 2)?;
        if owned {
            Err(PgRunsError::ItemOwned)
        } else if target && written {
            Ok(())
        } else {
            Err(PgRunsError::NotFound)
        }
    }

    /// Retires `resource`: deletes its row, when a frame of the fenced run or the run's work item
    /// owns it, whichever run created it. Any other resource, such as one an interaction owns, is
    /// [`PgRunsError::NotFound`] and stays.
    pub async fn retire_resource(
        &self,
        fence: &RunFence,
        resource: ResourceId,
    ) -> Result<(), PgRunsError> {
        self.locked(async |tx| Self::retire_resource_in(tx, fence, resource).await)
            .await
    }

    /// [`PgRuns::retire_resource`] in the caller's `tx`.
    pub(crate) async fn retire_resource_in(
        tx: &LockedTx,
        fence: &RunFence,
        resource: ResourceId,
    ) -> Result<(), PgRunsError> {
        let columns = FenceColumns::of(fence)?;
        fenced(tx, sql::RETIRE_RESOURCE, &columns.with(&[&resource.0])).await
    }

    /// The resources of the work item of `project` and `issue`, by id.
    pub async fn resources(
        &self,
        project: &ProjectId,
        issue: IssueNumber,
    ) -> Result<Vec<ResourceRow>, PgRunsError> {
        let number = bigint(issue.0, "issue")?;
        self.snapshot(async |snapshot| {
            snapshot
                .client()
                .query(sql::RESOURCES, &[&project.0, &number])
                .await
                .map_err(pg)?
                .iter()
                .map(|row| resource_row(row, project, &issue))
                .collect()
        })
        .await
    }

    /// The runs admitted under `limit`; zero when none was.
    pub async fn admitted(&self, limit: &LimitKey) -> Result<u32, PgRunsError> {
        let key = KeyColumns::limit(limit)?;
        self.snapshot(async |snapshot| {
            match snapshot
                .client()
                .query_opt(sql::ADMITTED, &key.params())
                .await
                .map_err(pg)?
            {
                Some(row) => natural(get(&row, 0)?, "admitted"),
                None => Ok(0),
            }
        })
        .await
    }

    /// Records `event` as pending on `key`, with an id after every stored event's. Returns its
    /// id.
    pub async fn record_pending(
        &self,
        key: &OwnerKey,
        event: &NewPendingEvent,
    ) -> Result<Uuid, PgRunsError> {
        self.locked(async |tx| Self::record_pending_in(tx, key, event).await)
            .await
    }

    /// [`PgRuns::record_pending`] in the caller's `tx`.
    pub(crate) async fn record_pending_in(
        tx: &LockedTx,
        key: &OwnerKey,
        event: &NewPendingEvent,
    ) -> Result<Uuid, PgRunsError> {
        let columns = KeyColumns::owner(key)?;
        let trigger_kind = trigger_name(event.trigger_kind);
        let body = json_text(&event.event);
        let newest = tx
            .query_opt(sql::NEWEST_PENDING, &[])
            .await?
            .map(|row| get::<Uuid>(&row, 0))
            .transpose()?;
        let id = watch::next_id(newest).map_err(|error| PgRunsError::Id(error.to_string()))?;
        let [project, kind, number, group] = columns.params();
        tx.execute(
            sql::INSERT_PENDING,
            &[
                project,
                kind,
                number,
                group,
                &id,
                &event.pipeline,
                &trigger_kind,
                &body,
            ],
        )
        .await?;
        Ok(id)
    }

    /// The pending events of `key`, oldest first.
    pub async fn pending(&self, key: &OwnerKey) -> Result<Vec<PendingEvent>, PgRunsError> {
        let columns = KeyColumns::owner(key)?;
        self.snapshot(async |snapshot| {
            snapshot
                .client()
                .query(sql::PENDING, &columns.params())
                .await
                .map_err(pg)?
                .iter()
                .map(|row| {
                    let body: String = get(row, 3)?;
                    Ok(PendingEvent {
                        id: get(row, 0)?,
                        event: NewPendingEvent {
                            pipeline: get(row, 1)?,
                            trigger_kind: trigger_kind(get(row, 2)?)?,
                            event: json_value(&body, "pending event")?,
                        },
                        recorded_at: get(row, 4)?,
                    })
                })
                .collect()
        })
        .await
    }

    /// Deletes the pending events `ids` of `key`. Returns how many it deleted.
    pub async fn drop_pending(&self, key: &OwnerKey, ids: &[Uuid]) -> Result<u64, PgRunsError> {
        self.locked(async |tx| Self::drop_pending_in(tx, key, ids).await)
            .await
    }

    /// Makes `runner` the home of each active run with no home that one of the jobs `jobs`, by
    /// their keys, is bound to, in the caller's `tx`: a runner's claim calls it once it has
    /// granted them, under the queue's lock. A run that has a home, or has ended, keeps its home
    /// as it is. Returns how many runs it gave a home.
    pub(crate) async fn claim_home_in(
        tx: &LockedTx,
        jobs: &[i64],
        runner: &str,
    ) -> Result<u64, TxError> {
        let jobs = jobs.to_vec();
        tx.execute(sql::CLAIM_HOME, &[&jobs, &runner]).await
    }

    /// [`PgRuns::drop_pending`] in the caller's `tx`.
    pub(crate) async fn drop_pending_in(
        tx: &LockedTx,
        key: &OwnerKey,
        ids: &[Uuid],
    ) -> Result<u64, PgRunsError> {
        let columns = KeyColumns::owner(key)?;
        let ids = ids.to_vec();
        let [project, kind, number, group] = columns.params();
        Ok(tx
            .execute(sql::DROP_PENDING, &[project, kind, number, group, &ids])
            .await?)
    }
}
