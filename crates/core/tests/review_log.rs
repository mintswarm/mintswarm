//! `ObserveService.ListReviewLog` (design #1893, §5 and §6) over a store that serves ready-made
//! entries and documents: every field of the three entry kinds in both views, an unknown view
//! read as basic, no document opened in the basic view, both document forms, the cut of
//! untrusted text, the gates, the answers and what a broken answering document leaves, a blob
//! store that fails, the end of a full page at 2 MiB, every error, and the page token. Which
//! revisions are entries, the round and the filters are SQL's, in `review_log_pg.rs`.

#![cfg(test)]

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use deadpool_postgres::PoolError;
use mintswarm_core::item_dag::MemoryItemDag;
use mintswarm_core::observe::{ERROR_DOMAIN, ObserveService};
use mintswarm_core::queue::{
    DirectiveQuery, JobReads, JobSelect, ListedBudget, ListedDirectives, ListedJobs, ListedRuns,
    PgJobQueueError, RunQuery,
};
use mintswarm_core::runs::{
    JudgedRevision, LogBody, LogEntry, LogKind, LogPage, LogQuery, PgRunsError, ReviewLogReads,
    RevisionId, RunId, StoredDocument,
};
use mintswarm_core::testing::item_dag::{PROJECT, project_view};
use mintswarm_core::watch::ProjectAdmission;
use mintswarm_domain::ArtefactKind;
use mintswarm_domain::gate_report::GateReportVerdict;
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{AttemptId, IssueNumber, JobId, ProjectId};
use mintswarm_domain::records::{FindingCounts, ReviewVerdict};
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::job::queue::RetrySettings;
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1 as runner;
use mintswarm_proto::watch::v1::UntrustedText;
use mintswarm_rules::frontmatter::DataForm;
use prost::Message;
use serde_json::{Value, json};
use tonic::{Code, Request, Status};
use tonic_types::StatusExt;
use uuid::Uuid;

/// The bytes a full page may take unless it holds one entry.
const PAGE_BYTES: usize = 2 * 1024 * 1024;

/// The bytes an untrusted text is cut at.
const TEXT_LIMIT: usize = 4_096;

/// A full commit id.
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// The time every entry was recorded.
fn recorded() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

/// How a stored document fails to be read.
#[derive(Clone, Copy, Debug)]
enum Fails {
    /// The store is unreachable.
    Unreachable,
    /// The store fails otherwise.
    Broken,
}

impl Fails {
    fn error(self) -> PgRunsError {
        match self {
            Self::Unreachable => PgRunsError::Pool(PoolError::Closed),
            Self::Broken => PgRunsError::OutOfRange("the blob store is broken".to_owned()),
        }
    }
}

/// A store that knows [`PROJECT`], serves its entries newest first, as the SQL read would after
/// its filters, and its documents by sha256; no other read is asked of it.
#[derive(Default)]
struct FakeLog {
    /// The entries, newest first.
    entries: Vec<LogEntry>,
    /// The stored documents by sha256.
    documents: HashMap<String, Vec<u8>>,
    /// The documents whose read fails, by sha256.
    failing: HashMap<String, Fails>,
    /// The page read fails.
    page_fails: Option<Fails>,
    /// What the service asked of it.
    records: Arc<Records>,
}

/// What the service asked of a [`FakeLog`].
#[derive(Default)]
struct Records {
    /// The queries, in order.
    queries: Mutex<Vec<LogQuery>>,
    /// The documents, by sha256, in order.
    asked: Mutex<Vec<String>>,
}

impl Records {
    fn queries(&self) -> Vec<LogQuery> {
        self.queries.lock().unwrap().clone()
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

impl FakeLog {
    fn with(entries: Vec<LogEntry>) -> Self {
        Self {
            entries,
            ..Self::default()
        }
    }

    fn document(mut self, sha256: &str, text: impl Into<Vec<u8>>) -> Self {
        self.documents.insert(sha256.to_owned(), text.into());
        self
    }

    fn failing(mut self, sha256: &str, fails: Fails) -> Self {
        self.failing.insert(sha256.to_owned(), fails);
        self
    }
}

impl JobReads for FakeLog {
    async fn jobs(&self, _select: &JobSelect) -> Result<ListedJobs, PgJobQueueError> {
        unreachable!("ListReviewLog reads no jobs")
    }

    async fn budget(
        &self,
        _project: &ProjectId,
        _liveness: Duration,
    ) -> Result<ListedBudget, PgJobQueueError> {
        unreachable!("ListReviewLog reads no budget")
    }

    async fn stage_runs(&self, _query: &RunQuery) -> Result<ListedRuns, PgJobQueueError> {
        unreachable!("ListReviewLog reads no stage runs")
    }

    async fn directives(
        &self,
        _query: &DirectiveQuery,
    ) -> Result<ListedDirectives, PgJobQueueError> {
        unreachable!("ListReviewLog reads no directives")
    }
}

impl ReviewLogReads for FakeLog {
    async fn review_log(&self, query: &LogQuery) -> Result<LogPage, PgRunsError> {
        self.records.queries.lock().unwrap().push(query.clone());
        if let Some(fails) = self.page_fails {
            return Err(fails.error());
        }
        if query.project.0 != PROJECT {
            return Ok(LogPage::default());
        }
        let mut entries: Vec<LogEntry> = self
            .entries
            .iter()
            .filter(|entry| query.after.is_none_or(|after| entry.id < after))
            .cloned()
            .collect();
        let more = entries.len() > query.limit;
        entries.truncate(query.limit);
        Ok(LogPage {
            known: true,
            entries,
            more,
        })
    }

    async fn stored_document(&self, sha256: &str) -> Result<Option<Vec<u8>>, PgRunsError> {
        self.records.asked.lock().unwrap().push(sha256.to_owned());
        if let Some(fails) = self.failing.get(sha256) {
            return Err(fails.error());
        }
        Ok(self.documents.get(sha256).cloned())
    }
}

fn service(log: FakeLog) -> ObserveService<MemoryItemDag, FakeLog> {
    ObserveService::new(
        MemoryItemDag::new().with_project(project_view()),
        log,
        RetrySettings::default(),
        ProjectAdmission::default(),
        GitHost::default(),
    )
}

/// The request of the first page of [`PROJECT`] in `view`.
fn request(view: pb::ReviewLogView) -> pb::ListReviewLogRequest {
    pb::ListReviewLogRequest {
        project: PROJECT.to_owned(),
        view: view as i32,
        ..pb::ListReviewLogRequest::default()
    }
}

async fn ask(
    service: &ObserveService<MemoryItemDag, FakeLog>,
    request: pb::ListReviewLogRequest,
) -> Result<pb::ListReviewLogResponse, Status> {
    service
        .list_review_log(Request::new(request))
        .await
        .map(tonic::Response::into_inner)
}

async fn page(
    service: &ObserveService<MemoryItemDag, FakeLog>,
    request: pb::ListReviewLogRequest,
) -> pb::ListReviewLogResponse {
    ask(service, request).await.expect("a page")
}

/// Checks that `result` is the error of `code` and `reason` in the service's domain, and gives
/// its metadata.
fn assert_status<T: std::fmt::Debug>(
    result: Result<T, Status>,
    code: Code,
    reason: &str,
) -> BTreeMap<String, String> {
    let status = result.expect_err("an error");
    assert_eq!(status.code(), code, "{status:?}");
    let details = status.get_error_details();
    let info = details.error_info().expect("an ErrorInfo");
    assert_eq!(info.reason, reason);
    assert_eq!(info.domain, ERROR_DOMAIN);
    info.metadata
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// The id of entry `n`; a higher `n` is newer.
fn id(n: u128) -> RevisionId {
    RevisionId(Uuid::from_u128(
        0x0193_0000_0000_7000_8000_0000_0000_0000 + n,
    ))
}

/// The run every entry is of.
fn run() -> RunId {
    RunId(Uuid::from_u128(0x0193_0000_0000_7000_8000_1111_0000_0000))
}

/// A sha256 made of `c`.
fn sha(c: char) -> String {
    c.to_string().repeat(64)
}

/// A bare document of data kind `kind`.
fn bare(kind: ArtefactKind, sha256: &str) -> StoredDocument {
    StoredDocument {
        sha256: sha256.to_owned(),
        data_kind: kind,
        form: DataForm::Bare,
    }
}

/// Entry `n` with `body` and its own document `document`.
fn entry(n: u128, document: StoredDocument, body: LogBody) -> LogEntry {
    LogEntry {
        id: id(n),
        item: IssueNumber(7),
        run: run(),
        pipeline: "implement".to_owned(),
        call_path: "root/2/review".to_owned(),
        round: 3,
        judged: Some(JudgedRevision {
            kind: "pr_diff".to_owned(),
            revision: COMMIT.to_owned(),
        }),
        job: JobId("41".to_owned()),
        attempt: Some(AttemptId("a-1".to_owned())),
        recorded_at: recorded(),
        document,
        body,
    }
}

/// A review entry `n`, its document under `sha256` and its answer's under `answer`.
fn review(n: u128, sha256: &str, answer: Option<&str>) -> LogEntry {
    entry(
        n,
        bare(ArtefactKind::ReviewResult, sha256),
        LogBody::Review {
            verdict: ReviewVerdict::ChangesRequired,
            counts: FindingCounts {
                blocker: 0,
                major: 1,
                minor: 1,
                nit: 0,
            },
            answer: answer.map(|sha256| bare(ArtefactKind::AddressData, sha256)),
        },
    )
}

/// A gate entry `n`, its document under `sha256`.
fn gates(n: u128, sha256: &str) -> LogEntry {
    entry(
        n,
        bare(ArtefactKind::GateReport, sha256),
        LogBody::Gates {
            verdict: GateReportVerdict::Failed,
            passed: 1,
            failed: 1,
            skipped: 1,
        },
    )
}

/// A cap decision `n` on the review of entry `review`, its document under `sha256`.
fn cap(n: u128, sha256: &str, review: u128) -> LogEntry {
    LogEntry {
        attempt: None,
        judged: None,
        ..entry(
            n,
            bare(ArtefactKind::ApprovalRecord, sha256),
            LogBody::CapDecision {
                outcome: "accept".to_owned(),
                person: "ann".to_owned(),
                review: id(review),
            },
        )
    }
}

/// One finding `id` of severity `severity`, each text `text`.
fn finding(id: &str, severity: &str, text: &str) -> Value {
    json!({
        "id": id, "severity": severity, "location": text, "claim": text,
        "evidence": text, "suggested_fix": text,
    })
}

/// A bare `review_result` document with `findings`.
fn review_document(findings: Vec<Value>) -> String {
    json!({ "verdict": "changes_required", "findings": findings }).to_string()
}

/// The review document every review entry here has: findings F1 and F2.
fn two_findings() -> String {
    review_document(vec![
        finding("F1", "major", "one"),
        finding("F2", "minor", "two"),
    ])
}

/// A bare `address_data` document with `responses`.
fn address_document(responses: Value) -> String {
    json!({ "responses": responses }).to_string()
}

/// A bare `gate_report` document: a failing gate with a message and output, a passing one with
/// neither, and a skipped one with a message.
fn gate_document() -> String {
    json!({
        "round": 1, "commit": COMMIT, "verdict": "failed", "passed": 1, "failed": 1,
        "skipped": 1,
        "gates": [
            {"name": "rust-lint", "status": "failed", "message": "two warnings",
             "output": "warning: x\nwarning: y"},
            {"name": "rust-test", "status": "passed"},
            {"name": "web-test", "status": "skipped", "message": "no web change"},
        ],
    })
    .to_string()
}

/// `text` as untrusted text that was not cut.
fn whole(text: &str) -> Option<UntrustedText> {
    Some(UntrustedText {
        text: text.to_owned(),
        truncated: false,
        original_length: u32::try_from(text.len()).expect("a short text"),
    })
}

/// Finding `id` as served with each text `text`, of `severity`.
fn served_finding(
    id: &str,
    severity: runner::FindingSeverity,
    text: &str,
    answer: Option<pb::FindingAnswer>,
) -> pb::ReviewFinding {
    pb::ReviewFinding {
        id: whole(id),
        severity: severity as i32,
        location: whole(text),
        claim: whole(text),
        evidence: whole(text),
        suggested_fix: whole(text),
        answer,
    }
}

/// The fields every entry here shares, as served, with `body`.
fn served(n: u128, body: pb::review_log_entry::Body) -> pb::ReviewLogEntry {
    pb::ReviewLogEntry {
        entry: id(n).0.hyphenated().to_string(),
        project: PROJECT.to_owned(),
        item: 7,
        run: run().0.hyphenated().to_string(),
        pipeline: "implement".to_owned(),
        call_path: "root/2/review".to_owned(),
        round: 3,
        judged: Some(pb::JudgedRevision {
            kind: "pr_diff".to_owned(),
            revision: COMMIT.to_owned(),
        }),
        job: "41".to_owned(),
        attempt: "a-1".to_owned(),
        recorded_at: Some(Timestamp::from(recorded())),
        body: Some(body),
    }
}

fn served_review(n: u128, findings: Vec<pb::ReviewFinding>) -> pb::ReviewLogEntry {
    served(
        n,
        pb::review_log_entry::Body::Review(pb::ReviewRound {
            verdict: runner::ReviewVerdict::ChangesRequired as i32,
            counts: Some(pb::FindingCounts {
                blocker: 0,
                major: 1,
                minor: 1,
                nit: 0,
            }),
            findings,
        }),
    )
}

fn served_gates(n: u128, gates: Vec<pb::GateOutcome>) -> pb::ReviewLogEntry {
    served(
        n,
        pb::review_log_entry::Body::Gates(pb::GateRound {
            verdict: runner::GateReportVerdict::Failed as i32,
            passed: 1,
            failed: 1,
            skipped: 1,
            gates,
        }),
    )
}

fn served_cap(n: u128, review: u128) -> pb::ReviewLogEntry {
    pb::ReviewLogEntry {
        judged: None,
        attempt: String::new(),
        ..served(
            n,
            pb::review_log_entry::Body::CapDecision(pb::CapDecision {
                outcome: "accept".to_owned(),
                person: "ann".to_owned(),
                review_entry: id(review).0.hyphenated().to_string(),
            }),
        )
    }
}

/// A log of a review, its gate round and a cap decision on the review, newest first, with every
/// document.
fn three_kinds() -> FakeLog {
    FakeLog::with(vec![
        cap(3, &sha('c'), 1),
        gates(2, &sha('b')),
        review(1, &sha('a'), Some(&sha('d'))),
    ])
    .document(&sha('a'), two_findings())
    .document(&sha('b'), gate_document())
    .document(
        &sha('d'),
        address_document(json!([
            {"finding": "F1", "response": "fixed", "commit": COMMIT, "detail": "Done."},
        ])),
    )
}

#[tokio::test]
async fn the_basic_view_serves_every_column_and_opens_no_document() {
    for view in [pb::ReviewLogView::Basic, pb::ReviewLogView::Unspecified] {
        let service = service(three_kinds());
        let page = page(&service, request(view)).await;
        assert_eq!(
            page.entries,
            [
                served_cap(3, 1),
                served_gates(2, Vec::new()),
                served_review(1, Vec::new())
            ],
            "{view:?}"
        );
        assert_eq!(page.next_page_token, "");
    }
    let unknown = service(three_kinds());
    let page = page(
        &unknown,
        pb::ListReviewLogRequest {
            view: 99,
            ..request(pb::ReviewLogView::Basic)
        },
    )
    .await;
    assert_eq!(
        page.entries[2],
        served_review(1, Vec::new()),
        "unknown is basic"
    );
}

#[tokio::test]
async fn the_basic_view_asks_the_store_for_no_document() {
    let log = three_kinds();
    let records = Arc::clone(&log.records);
    let service = service(log);
    page(&service, request(pb::ReviewLogView::Basic)).await;
    assert!(records.asked().is_empty(), "{:?}", records.asked());
    page(&service, request(pb::ReviewLogView::Full)).await;
    assert_eq!(records.asked(), [sha('b'), sha('a'), sha('d')]);
}

#[tokio::test]
async fn the_full_view_serves_findings_with_their_answers_and_gates_without_output() {
    let service = service(three_kinds());
    let page = page(&service, request(pb::ReviewLogView::Full)).await;
    let fixed = pb::FindingAnswer {
        response: runner::ResponseKind::Fixed as i32,
        commit: COMMIT.to_owned(),
        detail: whole("Done."),
    };
    assert_eq!(
        page.entries,
        [
            served_cap(3, 1),
            served_gates(
                2,
                vec![
                    pb::GateOutcome {
                        name: whole("rust-lint"),
                        status: runner::GateReportStatus::Failed as i32,
                        message: whole("two warnings"),
                    },
                    pb::GateOutcome {
                        name: whole("rust-test"),
                        status: runner::GateReportStatus::Passed as i32,
                        message: None,
                    },
                    pb::GateOutcome {
                        name: whole("web-test"),
                        status: runner::GateReportStatus::Skipped as i32,
                        message: whole("no web change"),
                    },
                ]
            ),
            served_review(
                1,
                vec![
                    served_finding("F1", runner::FindingSeverity::Major, "one", Some(fixed)),
                    served_finding("F2", runner::FindingSeverity::Minor, "two", None),
                ]
            ),
        ]
    );
}

#[tokio::test]
async fn a_document_in_frontmatter_reads_beside_the_header() {
    let mut entry = review(1, &sha('a'), None);
    entry.document.form = DataForm::Frontmatter;
    let text = "---\nstatus: complete\nartefact: review\nquestions: []\nreason: \"\"\n\
         verdict: changes_required\nfindings:\n  - {id: F1, severity: major, location: one, \
         claim: one, evidence: one, suggested_fix: one}\n---\n# Review\n\nProse.\n";
    let service = service(FakeLog::with(vec![entry]).document(&sha('a'), text));
    let page = page(&service, request(pb::ReviewLogView::Full)).await;
    assert_eq!(
        page.entries,
        [served_review(
            1,
            vec![served_finding(
                "F1",
                runner::FindingSeverity::Major,
                "one",
                None
            )]
        )]
    );
}

#[tokio::test]
async fn untrusted_text_is_cut_at_4096_bytes_before_a_character() {
    // A two-byte character spans bytes 4095 and 4096, so the cut is at 4095.
    let long = format!("{}é tail", "a".repeat(TEXT_LIMIT - 1));
    let service = service(FakeLog::with(vec![review(1, &sha('a'), None)]).document(
        &sha('a'),
        review_document(vec![finding("F1", "nit", &long)]),
    ));
    let page = page(&service, request(pb::ReviewLogView::Full)).await;
    let Some(pb::review_log_entry::Body::Review(round)) = &page.entries[0].body else {
        panic!("a review round");
    };
    let cut = UntrustedText {
        text: "a".repeat(TEXT_LIMIT - 1),
        truncated: true,
        original_length: u32::try_from(long.len()).expect("a short text"),
    };
    let finding = &round.findings[0];
    for text in [
        &finding.location,
        &finding.claim,
        &finding.evidence,
        &finding.suggested_fix,
    ] {
        assert_eq!(text.as_ref(), Some(&cut));
    }
    assert_eq!(finding.id, whole("F1"));
}

/// The answers served to findings F1 and F2 when the answering document is `answer`.
async fn answers(answer: Option<Vec<u8>>) -> Vec<Option<pb::FindingAnswer>> {
    let mut log = FakeLog::with(vec![review(1, &sha('a'), Some(&sha('d')))])
        .document(&sha('a'), two_findings());
    if let Some(answer) = answer {
        log = log.document(&sha('d'), answer);
    }
    let page = page(&service(log), request(pb::ReviewLogView::Full)).await;
    let Some(pb::review_log_entry::Body::Review(round)) = &page.entries[0].body else {
        panic!("a review round");
    };
    round
        .findings
        .iter()
        .map(|finding| finding.answer.clone())
        .collect()
}

#[tokio::test]
async fn answers_match_by_finding_and_a_commit_is_served_only_when_full() {
    let answered = answers(Some(
        address_document(json!([
            {"finding": "F2", "response": "fixed", "commit": "abc123", "detail": "Done."},
            {"finding": "F9", "response": "left", "detail": "Not ours."},
        ]))
        .into(),
    ))
    .await;
    assert_eq!(
        answered,
        [
            None,
            Some(pb::FindingAnswer {
                response: runner::ResponseKind::Fixed as i32,
                commit: String::new(),
                detail: whole("Done."),
            }),
        ]
    );
    let disputed = answers(Some(
        address_document(json!([
            {"finding": "F1", "response": "disputed", "detail": "It holds."},
        ]))
        .into(),
    ))
    .await;
    assert_eq!(
        disputed[0],
        Some(pb::FindingAnswer {
            response: runner::ResponseKind::Disputed as i32,
            commit: String::new(),
            detail: whole("It holds."),
        })
    );
}

#[tokio::test]
async fn a_missing_or_unreadable_answering_document_leaves_the_findings_unanswered() {
    let none = vec![None, None];
    let unanswered =
        FakeLog::with(vec![review(1, &sha('a'), None)]).document(&sha('a'), two_findings());
    let page = page(&service(unanswered), request(pb::ReviewLogView::Full)).await;
    let Some(pb::review_log_entry::Body::Review(round)) = &page.entries[0].body else {
        panic!("a review round");
    };
    assert!(
        round
            .findings
            .iter()
            .all(|finding| finding.answer.is_none())
    );
    for (what, answer) in [
        ("missing", None),
        ("not UTF-8", Some(vec![0xff, 0xfe, b'x'])),
        ("not YAML", Some(b"responses: [".to_vec())),
        ("not an address round", Some(two_findings().into_bytes())),
        (
            "marked",
            Some(format!("---\n{}", address_document(json!([]))).into_bytes()),
        ),
    ] {
        assert_eq!(answers(answer).await, none, "{what}");
    }
}

#[tokio::test]
async fn a_failing_blob_store_fails_the_read() {
    for (fails, code, reason) in [
        (
            Fails::Unreachable,
            Code::Unavailable,
            "DATABASE_UNAVAILABLE",
        ),
        (Fails::Broken, Code::Internal, "DATABASE_FAILED"),
    ] {
        let own =
            FakeLog::with(vec![review(1, &sha('a'), Some(&sha('d')))]).failing(&sha('a'), fails);
        assert_status(
            ask(&service(own), request(pb::ReviewLogView::Full)).await,
            code,
            reason,
        );
        let answering = FakeLog::with(vec![review(1, &sha('a'), Some(&sha('d')))])
            .document(&sha('a'), two_findings())
            .failing(&sha('d'), fails);
        assert_status(
            ask(&service(answering), request(pb::ReviewLogView::Full)).await,
            code,
            reason,
        );
        let gate = FakeLog::with(vec![gates(1, &sha('b'))]).failing(&sha('b'), fails);
        assert_status(
            ask(&service(gate), request(pb::ReviewLogView::Full)).await,
            code,
            reason,
        );
        let mut listing = FakeLog::with(Vec::new());
        listing.page_fails = Some(fails);
        assert_status(
            ask(&service(listing), request(pb::ReviewLogView::Basic)).await,
            code,
            reason,
        );
    }
}

#[tokio::test]
async fn an_own_document_that_is_missing_or_does_not_read_is_internal() {
    for (what, document) in [
        ("missing", None),
        ("not UTF-8", Some(vec![0xff, 0xfe])),
        ("not YAML", Some(b"verdict: [".to_vec())),
        ("no findings", Some(br#"{"verdict": "pass"}"#.to_vec())),
        (
            "an address round",
            Some(address_document(json!([])).into_bytes()),
        ),
    ] {
        for entry in [review(1, &sha('a'), None), gates(1, &sha('a'))] {
            let mut log = FakeLog::with(vec![entry]);
            if let Some(document) = &document {
                log = log.document(&sha('a'), document.clone());
            }
            let service = service(log);
            assert_status(
                ask(&service, request(pb::ReviewLogView::Full)).await,
                Code::Internal,
                "DATABASE_FAILED",
            );
            let basic = ask(&service, request(pb::ReviewLogView::Basic)).await;
            assert!(basic.is_ok(), "{what}: the basic view opens nothing");
        }
    }
}

/// A review document with `n` findings, each text 4,096 bytes, so none is cut.
fn large_review(n: usize) -> String {
    let text = "x".repeat(TEXT_LIMIT);
    review_document(
        (0..n)
            .map(|at| finding(&format!("F{at}"), "minor", &text))
            .collect(),
    )
}

/// The encoded size of `entries` as a response's repeated field.
fn encoded(entries: &[pb::ReviewLogEntry]) -> usize {
    pb::ListReviewLogResponse {
        entries: entries.to_vec(),
        next_page_token: String::new(),
    }
    .encoded_len()
}

#[tokio::test]
async fn a_full_page_ends_before_2_mib_and_holds_at_least_one_entry() {
    // Each large entry is about 1.2 MiB, so two do not fit one page, and the very large one,
    // about 2.3 MiB, fits none with another.
    let log = FakeLog::with(vec![
        review(6, &sha('s'), None),
        review(5, &sha('l'), None),
        review(4, &sha('l'), None),
        review(3, &sha('v'), None),
        review(2, &sha('s'), None),
        review(1, &sha('s'), None),
    ])
    .document(&sha('s'), two_findings())
    .document(&sha('l'), large_review(75))
    .document(&sha('v'), large_review(145));
    let service = service(log);
    let mut seen = Vec::new();
    let mut sizes = Vec::new();
    let mut token = String::new();
    loop {
        let page = page(
            &service,
            pb::ListReviewLogRequest {
                page_token: token,
                ..request(pb::ReviewLogView::Full)
            },
        )
        .await;
        assert!(!page.entries.is_empty(), "a page holds one entry at least");
        let size = encoded(&page.entries);
        if page.entries.len() > 1 {
            assert!(size <= PAGE_BYTES, "{size}");
        }
        sizes.push((page.entries.len(), size));
        seen.extend(page.entries.iter().map(|entry| entry.entry.clone()));
        token = page.next_page_token;
        if token.is_empty() {
            break;
        }
    }
    let expected: Vec<String> = (1..=6)
        .rev()
        .map(|n| id(n).0.hyphenated().to_string())
        .collect();
    assert_eq!(seen, expected, "no gap and no repeat");
    let counts: Vec<usize> = sizes.iter().map(|(count, _)| *count).collect();
    assert_eq!(counts, [2, 1, 1, 2], "{sizes:?}");
    assert!(
        sizes[2].1 > PAGE_BYTES,
        "the very large entry is served alone"
    );

    // The basic view takes them all on one page.
    let basic = page(&service, request(pb::ReviewLogView::Basic)).await;
    assert_eq!(basic.entries.len(), 6);
    assert_eq!(basic.next_page_token, "");
}

#[tokio::test]
async fn the_request_reaches_the_store_checked_and_sorted() {
    let log = FakeLog::with(Vec::new());
    let records = Arc::clone(&log.records);
    let service = service(log);
    let after = SystemTime::UNIX_EPOCH + Duration::from_nanos(1_500_000);
    page(
        &service,
        pb::ListReviewLogRequest {
            item: 7,
            kinds: vec![
                pb::ReviewLogEntryKind::CapDecision as i32,
                pb::ReviewLogEntryKind::Review as i32,
                pb::ReviewLogEntryKind::CapDecision as i32,
            ],
            judged_kinds: vec!["plan".to_owned(), "pr_diff".to_owned(), "plan".to_owned()],
            passed: Some(false),
            recorded_after: Some(Timestamp::from(after)),
            page_size: 500,
            ..request(pb::ReviewLogView::Full)
        },
    )
    .await;
    assert_eq!(
        records.queries(),
        [LogQuery {
            project: ProjectId(PROJECT.to_owned()),
            item: Some(IssueNumber(7)),
            kinds: vec![LogKind::Review, LogKind::CapDecision],
            judged_kinds: vec!["plan".to_owned(), "pr_diff".to_owned()],
            passed: Some(false),
            recorded_after: Some(after),
            after: None,
            limit: 200,
        }]
    );
    page(&service, request(pb::ReviewLogView::Basic)).await;
    let query = records.queries().pop().expect("a query");
    assert_eq!((query.kinds, query.limit), (Vec::new(), 50));
}

#[tokio::test]
async fn bad_requests_are_refused_before_the_store_is_asked() {
    let log = FakeLog::with(vec![review(1, &sha('a'), None)]);
    let records = Arc::clone(&log.records);
    let service = service(log);
    let invalid = |request: pb::ListReviewLogRequest| ask(&service, request);
    for kinds in [vec![0], vec![1, 9]] {
        let metadata = assert_status(
            invalid(pb::ListReviewLogRequest {
                kinds,
                ..request(pb::ReviewLogView::Basic)
            })
            .await,
            Code::InvalidArgument,
            "FILTER_INVALID",
        );
        assert_eq!(metadata.get("field").map(String::as_str), Some("kinds"));
    }
    let metadata = assert_status(
        invalid(pb::ListReviewLogRequest {
            item: u64::MAX,
            ..request(pb::ReviewLogView::Basic)
        })
        .await,
        Code::InvalidArgument,
        "FILTER_INVALID",
    );
    assert_eq!(metadata.get("field").map(String::as_str), Some("item"));
    let metadata = assert_status(
        invalid(pb::ListReviewLogRequest {
            recorded_after: Some(Timestamp {
                seconds: i64::MAX,
                nanos: 0,
            }),
            ..request(pb::ReviewLogView::Basic)
        })
        .await,
        Code::InvalidArgument,
        "FILTER_INVALID",
    );
    assert_eq!(
        metadata.get("field").map(String::as_str),
        Some("recorded_after")
    );
    assert_status(
        invalid(pb::ListReviewLogRequest {
            page_size: -1,
            ..request(pb::ReviewLogView::Basic)
        })
        .await,
        Code::InvalidArgument,
        "PAGE_SIZE_INVALID",
    );
    assert_status(
        invalid(pb::ListReviewLogRequest {
            page_token: "not a token".to_owned(),
            ..request(pb::ReviewLogView::Basic)
        })
        .await,
        Code::InvalidArgument,
        "PAGE_TOKEN_INVALID",
    );
    assert!(records.queries().is_empty(), "{:?}", records.queries());

    let metadata = assert_status(
        invalid(pb::ListReviewLogRequest {
            project: "nope".to_owned(),
            ..request(pb::ReviewLogView::Basic)
        })
        .await,
        Code::NotFound,
        "PROJECT_NOT_FOUND",
    );
    assert_eq!(metadata.get("project").map(String::as_str), Some("nope"));
}

#[tokio::test]
async fn a_token_is_bound_to_the_read_project_and_filters_but_not_view_or_size() {
    let entries: Vec<LogEntry> = (1..=5).rev().map(|n| gates(n, &sha('b'))).collect();
    let service = service(FakeLog::with(entries).document(&sha('b'), gate_document()));
    let first = page(
        &service,
        pb::ListReviewLogRequest {
            page_size: 2,
            ..request(pb::ReviewLogView::Basic)
        },
    )
    .await;
    assert_eq!(first.entries.len(), 2);
    let token = first.next_page_token;
    assert!(!token.is_empty());

    // The view and the page size may change between pages.
    let second = page(
        &service,
        pb::ListReviewLogRequest {
            page_size: 3,
            page_token: token.clone(),
            ..request(pb::ReviewLogView::Full)
        },
    )
    .await;
    let ids: Vec<String> = second
        .entries
        .iter()
        .map(|entry| entry.entry.clone())
        .collect();
    let expected: Vec<String> = (1..=3)
        .rev()
        .map(|n| id(n).0.hyphenated().to_string())
        .collect();
    assert_eq!(ids, expected);
    assert_eq!(second.next_page_token, "", "the last page");

    let other_filter = pb::ListReviewLogRequest {
        passed: Some(true),
        page_token: token.clone(),
        ..request(pb::ReviewLogView::Basic)
    };
    let other_project = pb::ListReviewLogRequest {
        project: "other".to_owned(),
        page_token: token,
        ..request(pb::ReviewLogView::Basic)
    };
    for other in [other_filter, other_project] {
        assert_status(
            ask(&service, other).await,
            Code::InvalidArgument,
            "PAGE_TOKEN_INVALID",
        );
    }
}
