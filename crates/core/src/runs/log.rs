//! The review log's read (design #1893, §4.4 to §4.6 and §6): a page of a project's review
//! rounds, gate rounds and cap decisions, read from `run_revisions` in one lock-free snapshot,
//! newest first.
//!
//! - **Entries.** A revision with a job whose data kind is `review_result` or `gate_report`, and
//!   an `approval_record` made at a review cap that refers to the review it answers. Copies,
//!   which have no job, are never entries. Entries are read whatever their validity.
//! - **The round** of an entry counts the revisions of the same run, call path and output whose
//!   id is at or below its own; a cap decision has the round of its review.
//! - **The answer** to a review is the newest `address_data` revision with a job that refers to
//!   it. Only its document's place is read here; the Control API's handler opens it.
//! - **The summary** is read from its column, never from the document. One that lacks a value or
//!   holds an unknown verdict is [`PgRunsError::OutOfRange`].
//!
//! [`ReviewLogReads`] is the read the Control API's `ObserveService` holds:
//! [`PgJobQueue`] implements it with [`PgRuns`] and [`PgBlobs`] over its own pool. Every
//! statement is in `runs/sql.rs`.

use std::future::Future;
use std::time::SystemTime;

use mintswarm_domain::ArtefactKind;
use mintswarm_domain::GateReportVerdict;
use mintswarm_domain::ids::{AttemptId, IssueNumber, JobId, ProjectId};
use mintswarm_domain::records::{FindingCounts, ReviewVerdict};
use mintswarm_rules::frontmatter::DataForm;
use serde_json::Value;
use tokio_postgres::Row;
use uuid::Uuid;

use super::{
    JudgedRevision, PgRuns, PgRunsError, RevisionId, RunId, bigint, data_kind, get, json_value,
    out_of_range, pg, sql, unsigned,
};
use crate::blob::{BlobStore, PgBlobError, PgBlobs};
use crate::item_dag::micros;
use crate::queue::PgJobQueue;

#[cfg(all(test, feature = "pg-tests"))]
mod unanswered_test;

/// What a review log entry records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LogKind {
    /// A review round, a `review_result` revision.
    Review,
    /// A gate round, a `gate_report` revision.
    Gates,
    /// A cap decision, an `approval_record` revision made at a review cap.
    CapDecision,
}

impl LogKind {
    /// Every kind.
    pub const ALL: [Self; 3] = [Self::Review, Self::Gates, Self::CapDecision];

    /// The data kind of the revisions of this kind.
    pub fn data_kind(self) -> ArtefactKind {
        match self {
            Self::Review => ArtefactKind::ReviewResult,
            Self::Gates => ArtefactKind::GateReport,
            Self::CapDecision => ArtefactKind::ApprovalRecord,
        }
    }
}

/// A page of the review log to read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogQuery {
    /// The project.
    pub project: ProjectId,
    /// Only entries whose run is for this issue.
    pub item: Option<IssueNumber>,
    /// Only entries of these kinds; every kind when empty.
    pub kinds: Vec<LogKind>,
    /// Only entries whose judged kind is one of these; every entry when empty.
    pub judged_kinds: Vec<String>,
    /// Only passing review and gate rounds, or only failing ones; either leaves out cap
    /// decisions.
    pub passed: Option<bool>,
    /// Only entries recorded after this time, compared in whole microseconds.
    pub recorded_after: Option<SystemTime>,
    /// Only entries before this one in the order, the previous page's last.
    pub after: Option<RevisionId>,
    /// The most entries the page holds.
    pub limit: usize,
}

/// Where a revision's document is stored and in which form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredDocument {
    /// The sha256 its bytes are stored under in the blob store.
    pub sha256: String,
    /// The data kind it holds.
    pub data_kind: ArtefactKind,
    /// Where it holds its data: the whole text when the revision's kind is the data kind, the
    /// frontmatter block otherwise.
    pub form: DataForm,
}

impl StoredDocument {
    /// The document of a revision of kind `kind` and data kind `data_kind`, stored under
    /// `sha256`.
    fn of(kind: &str, data_kind: ArtefactKind, sha256: String) -> Self {
        let form = if kind == data_kind.as_str() {
            DataForm::Bare
        } else {
            DataForm::Frontmatter
        };
        Self {
            sha256,
            data_kind,
            form,
        }
    }
}

/// What an entry's kind records, from its summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogBody {
    /// A review round.
    Review {
        /// The verdict.
        verdict: ReviewVerdict,
        /// The findings counted by severity.
        counts: FindingCounts,
        /// The document of the latest address round that answers it.
        answer: Option<StoredDocument>,
    },
    /// A gate round.
    Gates {
        /// The verdict.
        verdict: GateReportVerdict,
        /// How many gates passed.
        passed: u32,
        /// How many failed.
        failed: u32,
        /// How many were skipped.
        skipped: u32,
    },
    /// A cap decision.
    CapDecision {
        /// The outcome, the pipeline's own name.
        outcome: String,
        /// Who answered.
        person: String,
        /// The review it answers.
        review: RevisionId,
    },
}

/// One entry of the review log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    /// The revision's id.
    pub id: RevisionId,
    /// The run's issue.
    pub item: IssueNumber,
    /// The run.
    pub run: RunId,
    /// The run's pipeline.
    pub pipeline: String,
    /// The call path of the call site that recorded it.
    pub call_path: String,
    /// Its round; that of its review for a cap decision.
    pub round: u32,
    /// What it judged.
    pub judged: Option<JudgedRevision>,
    /// The job that recorded it.
    pub job: JobId,
    /// The attempt that recorded it; `None` for a human call.
    pub attempt: Option<AttemptId>,
    /// When it was recorded.
    pub recorded_at: SystemTime,
    /// Its own document.
    pub document: StoredDocument,
    /// What its kind records.
    pub body: LogBody,
}

/// A page of the review log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogPage {
    /// Whether the project exists.
    pub known: bool,
    /// The entries, newest first.
    pub entries: Vec<LogEntry>,
    /// Whether more entries follow the page's last.
    pub more: bool,
}

/// The lock-free reads of the review log for the Control API.
pub trait ReviewLogReads: Send + Sync {
    /// A page of the review log, from one snapshot.
    fn review_log(
        &self,
        query: &LogQuery,
    ) -> impl Future<Output = Result<LogPage, PgRunsError>> + Send;

    /// The bytes stored under `sha256`; `None` when there are none.
    fn stored_document(
        &self,
        sha256: &str,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, PgRunsError>> + Send;
}

impl ReviewLogReads for PgJobQueue {
    async fn review_log(&self, query: &LogQuery) -> Result<LogPage, PgRunsError> {
        PgRuns::new(self.clone()).review_log(query).await
    }

    async fn stored_document(&self, sha256: &str) -> Result<Option<Vec<u8>>, PgRunsError> {
        PgBlobs::new(self.pool().clone())
            .with_bounds(self.bounds().clone())
            .get(sha256)
            .await
            .map_err(blob_error)
    }
}

/// A blob read's error as the review log's: a missing answer stays a missing answer.
fn blob_error(error: PgBlobError) -> PgRunsError {
    match error {
        PgBlobError::Pool(error) => PgRunsError::Pool(error),
        PgBlobError::Query(error) => PgRunsError::Postgres(error),
        PgBlobError::Unanswered(error) => PgRunsError::Unanswered(error),
    }
}

/// The text of `key` in `summary`.
fn summary_text<'a>(summary: &'a Value, key: &str) -> Result<&'a str, PgRunsError> {
    summary
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| out_of_range(format!("the summary's {key} is missing or not text")))
}

/// The count of `key` in `summary`.
fn summary_count(summary: &Value, key: &str) -> Result<u32, PgRunsError> {
    summary
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|count| u32::try_from(count).ok())
        .ok_or_else(|| out_of_range(format!("the summary's {key} is missing or not a count")))
}

/// The review verdict of `summary`, by its serde name.
fn review_verdict(summary: &Value) -> Result<ReviewVerdict, PgRunsError> {
    match summary_text(summary, "verdict")? {
        "pass" => Ok(ReviewVerdict::Pass),
        "changes_required" => Ok(ReviewVerdict::ChangesRequired),
        other => Err(out_of_range(format!("review verdict {other:?}"))),
    }
}

/// The gate round's verdict of `summary`, by its serde name.
fn gate_verdict(summary: &Value) -> Result<GateReportVerdict, PgRunsError> {
    match summary_text(summary, "verdict")? {
        "passed" => Ok(GateReportVerdict::Passed),
        "failed" => Ok(GateReportVerdict::Failed),
        other => Err(out_of_range(format!("gate verdict {other:?}"))),
    }
}

/// The body of an entry of data kind `kind` with `summary`, referring to `refers_to`, answered by
/// `answer`.
fn log_body(
    kind: ArtefactKind,
    summary: &Value,
    refers_to: Option<Uuid>,
    answer: Option<StoredDocument>,
) -> Result<LogBody, PgRunsError> {
    match kind {
        ArtefactKind::ReviewResult => Ok(LogBody::Review {
            verdict: review_verdict(summary)?,
            counts: FindingCounts {
                blocker: summary_count(summary, "blocker")?,
                major: summary_count(summary, "major")?,
                minor: summary_count(summary, "minor")?,
                nit: summary_count(summary, "nit")?,
            },
            answer,
        }),
        ArtefactKind::GateReport => Ok(LogBody::Gates {
            verdict: gate_verdict(summary)?,
            passed: summary_count(summary, "passed")?,
            failed: summary_count(summary, "failed")?,
            skipped: summary_count(summary, "skipped")?,
        }),
        ArtefactKind::ApprovalRecord => Ok(LogBody::CapDecision {
            outcome: summary_text(summary, "outcome")?.to_owned(),
            person: summary_text(summary, "person")?.to_owned(),
            review: refers_to
                .map(RevisionId)
                .ok_or_else(|| out_of_range("a cap decision refers to no review"))?,
        }),
        other => Err(out_of_range(format!(
            "data kind {:?} is no review log entry",
            other.as_str()
        ))),
    }
}

/// The entry of a [`sql::REVIEW_LOG`] row.
fn log_entry(row: &Row) -> Result<LogEntry, PgRunsError> {
    let kind = data_kind(get(row, 5)?)?;
    let judged_kind: Option<String> = get(row, 6)?;
    let judged_revision: Option<String> = get(row, 7)?;
    let job: Option<i64> = get(row, 8)?;
    let summary: Option<String> = get(row, 11)?;
    let summary = summary
        .as_deref()
        .map(|text| json_value(text, "summary"))
        .transpose()?
        .ok_or_else(|| out_of_range("an entry has no summary"))?;
    let round: i64 = get(row, 15)?;
    let answer_kind: Option<String> = get(row, 16)?;
    let answer_sha256: Option<String> = get(row, 17)?;
    let answer = answer_kind
        .zip(answer_sha256)
        .map(|(kind, sha256)| StoredDocument::of(&kind, ArtefactKind::AddressData, sha256));
    let document_kind: String = get(row, 12)?;
    Ok(LogEntry {
        id: RevisionId(get(row, 0)?),
        item: IssueNumber(unsigned(get(row, 1)?, "issue")?),
        run: RunId(get(row, 2)?),
        pipeline: get(row, 3)?,
        call_path: get(row, 4)?,
        round: u32::try_from(round).map_err(|_| out_of_range(format!("round {round}")))?,
        judged: judged_kind
            .zip(judged_revision)
            .map(|(kind, revision)| JudgedRevision { kind, revision }),
        job: JobId(
            job.ok_or_else(|| out_of_range("an entry has no job"))?
                .to_string(),
        ),
        attempt: get::<Option<String>>(row, 9)?.map(AttemptId),
        recorded_at: get(row, 10)?,
        document: StoredDocument::of(&document_kind, kind, get(row, 13)?),
        body: log_body(kind, &summary, get(row, 14)?, answer)?,
    })
}

impl PgRuns {
    /// A page of the review log of `query`'s project, newest first, from one read-only snapshot
    /// without the lock. A project that does not exist reads as not known, with no entries.
    pub async fn review_log(&self, query: &LogQuery) -> Result<LogPage, PgRunsError> {
        let item = query
            .item
            .as_ref()
            .map(|item| bigint(item.0, "item"))
            .transpose()?;
        let kinds: Vec<&str> = if query.kinds.is_empty() {
            &LogKind::ALL[..]
        } else {
            &query.kinds[..]
        }
        .iter()
        .map(|kind| kind.data_kind().as_str())
        .collect();
        let recorded_after = query.recorded_after.map(micros);
        let after = query.after.map(|id| id.0);
        let limit = query
            .limit
            .checked_add(1)
            .and_then(|limit| i64::try_from(limit).ok())
            .ok_or_else(|| out_of_range(format!("page size {}", query.limit)))?;
        self.snapshot(async |snapshot| {
            let client = snapshot.client();
            let known = client
                .query_one(sql::LOG_PROJECT, &[&query.project.0])
                .await
                .map_err(pg)?;
            if !get::<bool>(&known, 0)? {
                return Ok(LogPage::default());
            }
            let rows = client
                .query(
                    sql::REVIEW_LOG,
                    &[
                        &query.project.0,
                        &item,
                        &kinds,
                        &query.judged_kinds,
                        &query.passed,
                        &recorded_after,
                        &after,
                        &limit,
                    ],
                )
                .await
                .map_err(pg)?;
            let mut entries = rows.iter().map(log_entry).collect::<Result<Vec<_>, _>>()?;
            let more = entries.len() > query.limit;
            entries.truncate(query.limit);
            Ok(LogPage {
                known: true,
                entries,
                more,
            })
        })
        .await
    }
}
