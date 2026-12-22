//! `ListReviewLog` (design #1893, §5 and §6): a page of a project's review log, read by
//! [`ReviewLogReads::review_log`] in one snapshot, newest first, then mapped to the API's
//! entries.
//!
//! - **Checks first.** The page size, the filters and the token are checked before the store is
//!   asked. An unknown `view` reads as `BASIC`.
//! - **The `BASIC` view** opens no document: every field comes from the snapshot's columns.
//! - **The `FULL` view** opens each entry's own document after the snapshot, one at a time, with
//!   `read_data_document`, and its findings' answers from the latest address round's document.
//!   An own document that is missing, is not UTF-8 or does not read is `INTERNAL`; an answering
//!   one only loses its answers, with a warning in the log. A blob store that fails fails the
//!   read: `UNAVAILABLE` when it is unreachable, `INTERNAL` otherwise.
//! - **The page end.** A `FULL` page ends before an entry that would take a page that holds one
//!   already over [`PAGE_BYTES`], and always holds one, so an entry above 4 MiB is served whole.
//! - **Untrusted text** is cut at [`TEXT_LIMIT`] bytes on a UTF-8 boundary. A finding's answer
//!   carries a `commit` only when it is a full commit id.

use std::collections::HashMap;

use mintswarm_domain::gate_report::{GateReportData, GateReportStatus, GateReportVerdict};
use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::records::ReviewVerdict;
use mintswarm_domain::{
    AddressData, Finding, FindingResponse, ReviewResultData, Severity, review::Response,
};
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::frontmatter::DataFrontmatter;
use mintswarm_proto::runner::v1 as runner;
use mintswarm_rules::frontmatter::read_data_document;
use prost::Message;
use tonic::{Request, Response as GrpcResponse, Status};

use super::page_token::{self, After, Rpc};
use super::{
    ObserveService, after, enum_filter, invalid_filter, invalid_token, number_filter, page_size,
    project_not_found, read_failed, time_bound, timestamp,
};
use crate::runs::{
    LogBody, LogEntry, LogKind, LogQuery, PgRunsError, ReviewLogReads, RevisionId, StoredDocument,
    is_full_commit,
};
use crate::watch::untrusted_within;

/// The bytes a `FULL` page's entries may take, unless it holds one entry only: 2 MiB.
pub(crate) const PAGE_BYTES: usize = 2 * 1024 * 1024;

/// The bytes an untrusted text is cut at.
pub(crate) const TEXT_LIMIT: usize = 4_096;

/// A `ListReviewLog` request's filters, checked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReviewLogFilter {
    /// Only entries whose run is for this issue number.
    pub(crate) item: Option<mintswarm_domain::ids::IssueNumber>,
    /// Only entries of these kinds, sorted and each once; every kind when empty.
    pub(crate) kinds: Vec<pb::ReviewLogEntryKind>,
    /// Only entries whose judged kind is one of these, sorted and each once; every entry when
    /// empty.
    pub(crate) judged_kinds: Vec<String>,
    /// Only passing rounds, or only failing ones.
    pub(crate) passed: Option<bool>,
    /// Only entries recorded after this time.
    pub(crate) recorded_after: Option<std::time::SystemTime>,
}

/// A runs store error: `UNAVAILABLE` when no connection could be had, it closed or the database
/// did not answer in time, `INTERNAL` for any other, a stored value that does not read included.
fn runs_error(failure: PgRunsError) -> Status {
    let unreachable = match &failure {
        PgRunsError::Pool(_) | PgRunsError::Unanswered(_) => true,
        PgRunsError::Postgres(error) => error.is_closed(),
        _ => false,
    };
    read_failed(unreachable, &failure)
}

/// The store's kind of `kind`; the unspecified kind stands for none.
fn log_kind(kind: pb::ReviewLogEntryKind) -> Option<LogKind> {
    match kind {
        pb::ReviewLogEntryKind::Unspecified => None,
        pb::ReviewLogEntryKind::Review => Some(LogKind::Review),
        pb::ReviewLogEntryKind::Gates => Some(LogKind::Gates),
        pb::ReviewLogEntryKind::CapDecision => Some(LogKind::CapDecision),
    }
}

fn review_verdict(verdict: ReviewVerdict) -> runner::ReviewVerdict {
    match verdict {
        ReviewVerdict::Pass => runner::ReviewVerdict::Pass,
        ReviewVerdict::ChangesRequired => runner::ReviewVerdict::ChangesRequired,
    }
}

fn gate_verdict(verdict: GateReportVerdict) -> runner::GateReportVerdict {
    match verdict {
        GateReportVerdict::Passed => runner::GateReportVerdict::Passed,
        GateReportVerdict::Failed => runner::GateReportVerdict::Failed,
    }
}

fn gate_status(status: GateReportStatus) -> runner::GateReportStatus {
    match status {
        GateReportStatus::Passed => runner::GateReportStatus::Passed,
        GateReportStatus::Failed => runner::GateReportStatus::Failed,
        GateReportStatus::Skipped => runner::GateReportStatus::Skipped,
    }
}

fn severity(severity: Severity) -> runner::FindingSeverity {
    match severity {
        Severity::Blocker => runner::FindingSeverity::Blocker,
        Severity::Major => runner::FindingSeverity::Major,
        Severity::Minor => runner::FindingSeverity::Minor,
        Severity::Nit => runner::FindingSeverity::Nit,
    }
}

fn response_kind(response: Response) -> runner::ResponseKind {
    match response {
        Response::Fixed => runner::ResponseKind::Fixed,
        Response::Disputed => runner::ResponseKind::Disputed,
        Response::Left => runner::ResponseKind::Left,
    }
}

/// `text` as untrusted text cut at [`TEXT_LIMIT`].
fn text(text: &str) -> mintswarm_proto::watch::v1::UntrustedText {
    untrusted_within(text, TEXT_LIMIT)
}

/// An entry id as served: the hyphenated lower-case UUID.
fn entry_id(id: RevisionId) -> String {
    id.0.hyphenated().to_string()
}

fn answer(response: &FindingResponse) -> pb::FindingAnswer {
    pb::FindingAnswer {
        response: response_kind(response.response) as i32,
        commit: response
            .commit
            .as_deref()
            .filter(|commit| is_full_commit(commit))
            .map(str::to_owned)
            .unwrap_or_default(),
        detail: Some(text(&response.detail)),
    }
}

/// `finding` as served, with its answer from `answers`, by its id.
fn finding(finding: &Finding, answers: &HashMap<&str, &FindingResponse>) -> pb::ReviewFinding {
    pb::ReviewFinding {
        id: Some(text(&finding.id)),
        severity: severity(finding.severity) as i32,
        location: Some(text(&finding.location)),
        claim: Some(text(&finding.claim)),
        evidence: Some(text(&finding.evidence)),
        suggested_fix: Some(text(&finding.suggested_fix)),
        answer: answers
            .get(finding.id.as_str())
            .map(|response| answer(response)),
    }
}

fn gates(report: &GateReportData) -> Vec<pb::GateOutcome> {
    report
        .gates
        .iter()
        .map(|gate| pb::GateOutcome {
            name: Some(text(&gate.name)),
            status: gate_status(gate.status) as i32,
            message: gate.message.as_deref().map(text),
        })
        .collect()
}

/// Why a stored document could not be read: its store failed, or it is missing or does not
/// read.
enum DocumentFailure {
    Store(PgRunsError),
    Unreadable(String),
}

/// What `entry` takes in an encoded response: its field's tag, its length and its bytes.
fn encoded_size(entry: &pb::ReviewLogEntry) -> usize {
    let len = entry.encoded_len();
    1 + prost::length_delimiter_len(len) + len
}

impl<D, Q: ReviewLogReads> ObserveService<D, Q> {
    /// The data of `document`, read from the blob store.
    async fn document(
        &self,
        document: &StoredDocument,
    ) -> Result<DataFrontmatter, DocumentFailure> {
        let bytes = self
            .jobs
            .stored_document(&document.sha256)
            .await
            .map_err(DocumentFailure::Store)?
            .ok_or_else(|| {
                DocumentFailure::Unreadable(format!("no blob is stored under {}", document.sha256))
            })?;
        let text = String::from_utf8(bytes).map_err(|_| {
            DocumentFailure::Unreadable(format!("the blob {} is not UTF-8", document.sha256))
        })?;
        read_data_document(document.data_kind, document.form, &text).map_err(|error| {
            DocumentFailure::Unreadable(format!(
                "the blob {} does not read as {}: {error:?}",
                document.sha256,
                document.data_kind.as_str()
            ))
        })
    }

    /// The data of `entry`'s own document; any failure fails the read.
    async fn own_document(&self, entry: &LogEntry) -> Result<DataFrontmatter, Status> {
        match self.document(&entry.document).await {
            Ok(data) => Ok(data),
            Err(DocumentFailure::Store(failure)) => Err(runs_error(failure)),
            Err(DocumentFailure::Unreadable(why)) => Err(read_failed(
                false,
                &format!("review log entry {}: {why}", entry_id(entry.id)),
            )),
        }
    }

    /// The answers of the address document `answer` of `entry`, by finding id; none when there
    /// is no such document or it is missing or does not read, which is logged.
    async fn answers(
        &self,
        entry: &LogEntry,
        answer: Option<&StoredDocument>,
    ) -> Result<Option<AddressData>, Status> {
        let Some(answer) = answer else {
            return Ok(None);
        };
        match self.document(answer).await {
            Ok(DataFrontmatter::AddressData(data)) => Ok(Some(data)),
            Ok(_) => {
                tracing::warn!(
                    entry = %entry_id(entry.id),
                    "the answering document of a review log entry is no address round",
                );
                Ok(None)
            }
            Err(DocumentFailure::Store(failure)) => Err(runs_error(failure)),
            Err(DocumentFailure::Unreadable(why)) => {
                tracing::warn!(
                    entry = %entry_id(entry.id),
                    %why,
                    "the answering document of a review log entry does not read; its findings \
                     are served without answers",
                );
                Ok(None)
            }
        }
    }

    /// The review round of `entry`, its findings read when `full`.
    async fn review_round(
        &self,
        entry: &LogEntry,
        verdict: ReviewVerdict,
        counts: &mintswarm_domain::records::FindingCounts,
        answer: Option<&StoredDocument>,
        full: bool,
    ) -> Result<pb::ReviewRound, Status> {
        let mut round = pb::ReviewRound {
            verdict: review_verdict(verdict) as i32,
            counts: Some(pb::FindingCounts {
                blocker: counts.blocker,
                major: counts.major,
                minor: counts.minor,
                nit: counts.nit,
            }),
            findings: Vec::new(),
        };
        if !full {
            return Ok(round);
        }
        let DataFrontmatter::ReviewResult(ReviewResultData { findings, .. }) =
            self.own_document(entry).await?
        else {
            return Err(read_failed(
                false,
                &format!(
                    "review log entry {} is no review result",
                    entry_id(entry.id)
                ),
            ));
        };
        let answers = self.answers(entry, answer).await?;
        let by_id: HashMap<&str, &FindingResponse> = answers
            .as_ref()
            .and_then(|data| data.responses.as_ref())
            .into_iter()
            .flatten()
            .map(|response| (response.finding.as_str(), response))
            .collect();
        round.findings = findings
            .iter()
            .map(|listed| finding(listed, &by_id))
            .collect();
        Ok(round)
    }

    /// `entry` of `project` as served, its documents read when `full`.
    async fn entry_proto(
        &self,
        project: &str,
        entry: &LogEntry,
        full: bool,
    ) -> Result<pb::ReviewLogEntry, Status> {
        let body = match &entry.body {
            LogBody::Review {
                verdict,
                counts,
                answer,
            } => pb::review_log_entry::Body::Review(
                self.review_round(entry, *verdict, counts, answer.as_ref(), full)
                    .await?,
            ),
            LogBody::Gates {
                verdict,
                passed,
                failed,
                skipped,
            } => {
                let mut round = pb::GateRound {
                    verdict: gate_verdict(*verdict) as i32,
                    passed: *passed,
                    failed: *failed,
                    skipped: *skipped,
                    gates: Vec::new(),
                };
                if full {
                    let DataFrontmatter::GateReport(report) = self.own_document(entry).await?
                    else {
                        return Err(read_failed(
                            false,
                            &format!("review log entry {} is no gate report", entry_id(entry.id)),
                        ));
                    };
                    round.gates = gates(&report);
                }
                pb::review_log_entry::Body::Gates(round)
            }
            LogBody::CapDecision {
                outcome,
                person,
                review,
            } => pb::review_log_entry::Body::CapDecision(pb::CapDecision {
                outcome: outcome.clone(),
                person: person.clone(),
                review_entry: entry_id(*review),
            }),
        };
        Ok(pb::ReviewLogEntry {
            entry: entry_id(entry.id),
            project: project.to_owned(),
            item: entry.item.0,
            run: entry.run.0.hyphenated().to_string(),
            pipeline: entry.pipeline.clone(),
            call_path: entry.call_path.clone(),
            round: entry.round,
            judged: entry.judged.as_ref().map(|judged| pb::JudgedRevision {
                kind: judged.kind.clone(),
                revision: judged.revision.clone(),
            }),
            job: entry.job.0.clone(),
            attempt: entry
                .attempt
                .as_ref()
                .map(|attempt| attempt.0.clone())
                .unwrap_or_default(),
            recorded_at: Some(timestamp(entry.recorded_at)),
            body: Some(body),
        })
    }

    /// `ListReviewLog`: a page of the project's review log, newest first.
    pub async fn list_review_log(
        &self,
        request: Request<pb::ListReviewLogRequest>,
    ) -> Result<GrpcResponse<pb::ListReviewLogResponse>, Status> {
        let request = request.into_inner();
        let limit = page_size(request.page_size)?;
        let mut kinds = enum_filter(&request.kinds, pb::ReviewLogEntryKind::Unspecified, "kinds")?;
        kinds.sort_unstable();
        kinds.dedup();
        let log_kinds = kinds
            .iter()
            .map(|kind| log_kind(*kind).ok_or_else(|| invalid_filter("kinds")))
            .collect::<Result<Vec<_>, _>>()?;
        let mut judged_kinds = request.judged_kinds.clone();
        judged_kinds.sort_unstable();
        judged_kinds.dedup();
        let filter = ReviewLogFilter {
            item: number_filter(request.item, "item")?,
            kinds,
            judged_kinds,
            passed: request.passed,
            recorded_after: time_bound(request.recorded_after.as_ref(), "recorded_after")?,
        };
        let form = page_token::review_log_filter_form(&filter);
        let after = match after(&request.page_token, Rpc::ReviewLog, &request.project, &form)? {
            Some(After::Entry(id)) => Some(RevisionId(id)),
            Some(_) => return Err(invalid_token()),
            None => None,
        };
        let full = pb::ReviewLogView::try_from(request.view) == Ok(pb::ReviewLogView::Full);
        let project = ProjectId(request.project.clone());
        let page = self
            .jobs
            .review_log(&LogQuery {
                project: project.clone(),
                item: filter.item.clone(),
                kinds: log_kinds,
                judged_kinds: filter.judged_kinds.clone(),
                passed: filter.passed,
                recorded_after: filter.recorded_after,
                after,
                limit,
            })
            .await
            .map_err(runs_error)?;
        if !page.known {
            return Err(project_not_found(&project));
        }
        let mut more = page.more;
        let mut size = 0;
        let mut entries: Vec<(RevisionId, pb::ReviewLogEntry)> = Vec::new();
        for entry in &page.entries {
            let served = self.entry_proto(&request.project, entry, full).await?;
            if full {
                let taken = encoded_size(&served);
                if !entries.is_empty() && size + taken > PAGE_BYTES {
                    more = true;
                    break;
                }
                size += taken;
            }
            entries.push((entry.id, served));
        }
        let next_page_token = match entries.last() {
            Some((last, _)) if more => page_token::encode(
                Rpc::ReviewLog,
                &request.project,
                &form,
                &After::Entry(last.0),
            ),
            _ => String::new(),
        };
        Ok(GrpcResponse::new(pb::ListReviewLogResponse {
            entries: entries.into_iter().map(|(_, entry)| entry).collect(),
            next_page_token,
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tonic::Code;
    use tonic_types::StatusExt;

    use super::runs_error;
    use crate::queue::Unanswered;
    use crate::runs::PgRunsError;

    #[test]
    fn a_read_with_no_answer_is_unavailable() {
        let status = runs_error(PgRunsError::Unanswered(Unanswered::Statement(
            Duration::from_secs(30),
        )));
        assert_eq!(status.code(), Code::Unavailable);
        let reason = status.get_details_error_info().map(|info| info.reason);
        assert_eq!(reason.as_deref(), Some("DATABASE_UNAVAILABLE"));
    }
}
