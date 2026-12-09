//! The canonical human form of each data-only kind: the markdown code fixes for people to read an
//! artefact's data, which interpolation substitutes for an artefact of that kind.
//!
//! [`render`] matches every [`DataFrontmatter`] variant, one per data-only kind, with no wildcard
//! arm, so a data-only kind that [`mintswarm_domain::read_data`] reads but that has no form here
//! does not compile.
//!
//! # Contract
//!
//! Every line ends with LF. Every string from the data is [`inert`] text, with these exceptions:
//!
//! - the strings of a `questions` and an `assumptions` are carried as their bullets carry them;
//! - a gate's output in a `gate_report`, a `candidate`'s diff, a `refusal`'s content, a `steer`'s
//!   text and a `floor_record` hit's detail are written as cleaned lines inside a fenced block;
//! - a `verdict`'s envelope strings are carried as [`envelope::lines`] carries them, and its
//!   revision, an `approval_record`'s subject, an `approval_package`'s digests, a `candidate`'s
//!   commits and digests, a `pr_ref`'s head and run, and a `steer`'s time and edit time are code
//!   spans;
//! - a `review_result`'s findings are carried as [`findings::bullets`] carries them, the location
//!   in a code span;
//! - an `approval_package`'s text is written unchanged.
//!
//! A `result`:
//!
//! ```text
//! **Status:** <status>
//!
//! **Outcome:** <outcome>
//!
//! **Artefacts:**
//!
//! - <name> (<kind>)
//! ```
//!
//! - the status is its serde name, such as `cannot_proceed`;
//! - the outcome paragraph is there only when the result has an outcome;
//! - there is one bullet per artefact, in the order the result lists them;
//! - with no artefacts, the last paragraph is `**Artefacts:** None.`.
//!
//! A `questions` and an `assumptions` are their list's question bullets, as
//! [`questions::bullets`] writes them for a header's questions, with empty output for an empty
//! list. Their strings are carried as that renderer carries them, not as [`inert`] text: on one
//! line by the string rule the reader applies, and refused by the bullet rules where a bullet
//! could not carry them back unchanged.
//!
//! An `access_request`:
//!
//! ```text
//! **Access:** <access>
//!
//! **Purpose:** <purpose>
//!
//! **Reason:** <reason>
//! ```
//!
//! A `gate_report`:
//!
//! ````text
//! **Round:** <round>, at <commit>
//!
//! **Verdict:** <verdict>: <passed> passed, <failed> failed, <skipped> skipped
//!
//! **Gates:**
//!
//! - <name>: <status>, <message>
//!
//! **Output of <name>:**
//!
//! ```text
//! <output>
//! ```
//! ````
//!
//! - the verdict and each status are their serde names, such as `skipped`;
//! - there is one bullet per gate, in the order the report lists them, and `, <message>` is there
//!   only when the gate has a message;
//! - with no gates, the gates paragraph is `**Gates:** None.`;
//! - each gate with output, in list order, adds its `**Output of <name>:**` paragraph and a fenced
//!   `text` block of its output's lines, split as [`str::lines`] splits them: each line keeps its
//!   tabs and loses `\r` and every other character [`is_removed`] names, and the fence is one
//!   backtick longer than the cleaned output's longest backtick run, at least three.
//!
//! A `verdict` is its envelope's lines, as [`envelope::lines`] writes them for the packages and
//! the landing comments, followed by its revision as a code span:
//!
//! ```text
//! - **Confidence:** `<band name> · <confidence>`, <reason>
//! - **Hard triggers:** <every listed trigger in code spans, or none>
//! - **Doubt:** <statement>; if wrong: <consequence>; resolved by: <resolution>
//! - **Revision:** `<revision>`
//! ```
//!
//! An `approval_record` is one paragraph per field; every string from the data but the subject is
//! [`inert`] text, and the subject is a code span:
//!
//! ```text
//! **Action:** <call path>
//!
//! **Outcome:** <outcome>
//!
//! **Person:** <person>
//!
//! **Mode:** <mode>
//!
//! **Threshold:** <min confidence>
//!
//! **Subject:** `<subject>`
//! ```
//!
//! - the mode is its name as the records write it, such as `dangerously-auto`;
//! - the threshold paragraph is there only when the record has one.
//!
//! An `approval_package` is its text, then the digests it binds, each kind [`inert`] text and each
//! digest a code span:
//!
//! ```text
//! <text>
//!
//! **Binds:**
//!
//! - <kind> `<sha256>`
//! ```
//!
//! - the text is written unchanged, with a final LF added when it has none;
//! - there is one bullet per binding, in the order the package lists them;
//! - with no bindings, the last paragraph is `**Binds:** None.`.
//!
//! The package text is the one string a form writes unchanged: code (`build_package`) is its only
//! writer, so it is markdown fixed in code, and text an agent produced must never reach
//! this kind.
//!
//! A `candidate`:
//!
//! ````text
//! **Pull request:** <pr>
//!
//! **Head:** `<head>`
//!
//! **Base:** `<base>`
//!
//! **Plan revision:** `<plan sha256>`
//!
//! **Diff:** `<diff sha256>`
//!
//! ```diff
//! <diff>
//! ```
//! ````
//!
//! The diff is cleaned and fenced as a gate's output is, in a `diff` block. The form is for
//! reading only: cleaning removes `\r` and the other removed characters, so the block is never a
//! patch to apply.
//!
//! A `pr_ref`:
//!
//! ```text
//! **Repository:** <repository>
//!
//! **Pull request:** <number>
//!
//! **Head:** `<head>`
//!
//! **Opened by run:** `<run>`
//! ```
//!
//! A `refusal` is its kind's serde name, such as `checks_failed`, then its content, cleaned and
//! fenced as a gate's output is, in a `text` block:
//!
//! ````text
//! **Refusal:** <kind>
//!
//! ```text
//! <content>
//! ```
//! ````
//!
//! A `steer` is where it was given, by whom and why it counts, each a serde name but the author,
//! such as `issue_comment` and `account`, then when, with `, edited `<edited_at>`` only when it
//! was edited, then its URL, then the person's text, cleaned and fenced as a gate's output is, in
//! a `text` block, so that a heading or marker line in it stays inert:
//!
//! ````text
//! **Steer:** <kind> by <author>, via <via>
//!
//! **Given:** `<time>`, edited `<edited_at>`
//!
//! **Link:** <url>
//!
//! ```text
//! <text>
//! ```
//! ````
//!
//! A `review_result` is its verdict's serde name, such as `changes_required`, then its findings
//! as [`findings::bullets`] writes them:
//!
//! ```text
//! **Verdict:** <verdict>
//!
//! **Findings:**
//!
//! - **<id>** · `<severity>` · `<location>`: <claim>
//!   - Evidence: <evidence>
//!   - Fix: <suggested_fix>
//! ```
//!
//! With no findings, the last paragraph is `**Findings:** None.`.
//!
//! A `floor_record` is its outcome's serde name, `clean` or `hit`, with its counts, then each hit
//! in list order, its rule then its detail, cleaned and fenced as a gate's output is, in a `text`
//! block:
//!
//! ````text
//! **Outcome:** <outcome>: <evaluated> evaluated, <hit> hit, <not_evaluated> not evaluated
//!
//! **Hit <rule>:**
//!
//! ```text
//! <detail>
//! ```
//! ````
//!
//! With no hits, the last paragraph is `**Hits:** None.`.
//!
//! A `ticket_refs` is one bullet per ticket, in list order, then whether filing was partial,
//! `yes` or `no`:
//!
//! ```text
//! **Tickets:**
//!
//! - <key>: <number>, <url>
//!
//! **Partial:** <yes or no>
//! ```
//!
//! With no tickets, the first paragraph is `**Tickets:** None.`.
//!
//! # Errors
//!
//! The form of a `questions` or an `assumptions` fails as [`RenderError::Question`] for the first
//! question that breaks a bullet rule, as [`questions`] lists them, for example an id that is not
//! `q<n>` for the n-th item; a `result`, an `access_request`, a `gate_report`, a `verdict`, an
//! `approval_record`, an `approval_package`, a `candidate`, a `pr_ref`, a `refusal`, a `steer`,
//! a `review_result`, a `floor_record` and a `ticket_refs` always render.

use mintswarm_domain::records::{ReviewVerdict, SteerVia};
use mintswarm_domain::{
    AccessRequestData, ApprovalPackageData, ApprovalRecordData, CandidateData, DataFrontmatter,
    FloorOutcome, FloorRecordData, GateReportData, GateReportStatus, GateReportVerdict, PrRefData,
    RefusalData, RefusalKind, ResultData, ResultStatus, ReviewResultData, SteerData, SteerSource,
    TicketRefsData, VerdictData,
};

use super::{RenderError, envelope, findings, questions};
use crate::render::{fence_len, inert, is_removed, span};

/// The canonical human form of `data`, as the contract above writes it.
///
/// # Errors
///
/// [`RenderError::Question`] for the first question of a `questions` or an `assumptions` that
/// breaks a bullet rule; the other kinds always render.
pub fn render(data: &DataFrontmatter) -> Result<String, RenderError> {
    match data {
        DataFrontmatter::Result(result) => Ok(result_form(result)),
        DataFrontmatter::Questions(data) => questions::bullets(&data.questions),
        DataFrontmatter::Assumptions(data) => questions::bullets(&data.assumptions),
        DataFrontmatter::AccessRequest(data) => Ok(access_request_form(data)),
        DataFrontmatter::GateReport(data) => Ok(gate_report_form(data)),
        DataFrontmatter::Verdict(verdict) => Ok(verdict_form(verdict)),
        DataFrontmatter::ApprovalRecord(record) => Ok(record_form(record)),
        DataFrontmatter::ApprovalPackage(package) => Ok(package_form(package)),
        DataFrontmatter::Candidate(candidate) => Ok(candidate_form(candidate)),
        DataFrontmatter::PrRef(pr_ref) => Ok(pr_ref_form(pr_ref)),
        DataFrontmatter::Refusal(refusal) => Ok(refusal_form(refusal)),
        DataFrontmatter::Steer(steer) => Ok(steer_form(steer)),
        DataFrontmatter::ReviewResult(result) => Ok(review_result_form(result)),
        DataFrontmatter::FloorRecord(record) => Ok(floor_record_form(record)),
        DataFrontmatter::TicketRefs(refs) => Ok(ticket_refs_form(refs)),
    }
}

/// The form of a `floor_record`.
fn floor_record_form(record: &FloorRecordData) -> String {
    let mut out = format!(
        "**Outcome:** {}: {} evaluated, {} hit, {} not evaluated\n",
        floor_outcome(record.outcome),
        record.evaluated,
        record.hit,
        record.not_evaluated
    );
    if record.hits.is_empty() {
        out.push_str("\n**Hits:** None.\n");
        return out;
    }
    for hit in &record.hits {
        out.push_str(&format!("\n**Hit {}:**\n\n", inert(&hit.rule)));
        out.push_str(&fenced("text", &hit.detail));
    }
    out
}

/// The serde name of `outcome`.
const fn floor_outcome(outcome: FloorOutcome) -> &'static str {
    match outcome {
        FloorOutcome::Clean => "clean",
        FloorOutcome::Hit => "hit",
    }
}

/// The form of a `ticket_refs`.
fn ticket_refs_form(refs: &TicketRefsData) -> String {
    let mut out = if refs.tickets.is_empty() {
        "**Tickets:** None.\n".to_owned()
    } else {
        let mut out = "**Tickets:**\n\n".to_owned();
        for ticket in &refs.tickets {
            out.push_str(&format!(
                "- {}: {}, {}\n",
                inert(&ticket.key),
                ticket.number,
                inert(&ticket.url)
            ));
        }
        out
    };
    let partial = if refs.partial { "yes" } else { "no" };
    out.push_str(&format!("\n**Partial:** {partial}\n"));
    out
}

/// The form of a `steer`.
fn steer_form(steer: &SteerData) -> String {
    let mut out = format!(
        "**Steer:** {} by {}, via {}\n\n",
        steer_source(steer.kind),
        inert(&steer.author),
        steer_via(steer.via)
    );
    out.push_str(&format!("**Given:** {}", span(&steer.time)));
    if let Some(edited_at) = &steer.edited_at {
        out.push_str(&format!(", edited {}", span(edited_at)));
    }
    out.push_str(&format!("\n\n**Link:** {}\n\n", inert(&steer.url)));
    out.push_str(&fenced("text", &steer.text));
    out
}

/// The serde name of `source`.
const fn steer_source(source: SteerSource) -> &'static str {
    match source {
        SteerSource::IssueComment => "issue_comment",
        SteerSource::PrComment => "pr_comment",
        SteerSource::Review => "review",
        SteerSource::ReviewComment => "review_comment",
    }
}

/// The serde name of `via`.
const fn steer_via(via: SteerVia) -> &'static str {
    match via {
        SteerVia::Account => "account",
        SteerVia::Marker => "marker",
    }
}

/// The form of a `review_result`.
fn review_result_form(result: &ReviewResultData) -> String {
    let mut out = format!("**Verdict:** {}\n\n", review_verdict(result.verdict));
    if result.findings.is_empty() {
        out.push_str("**Findings:** None.\n");
        return out;
    }
    out.push_str("**Findings:**\n\n");
    out.push_str(&findings::bullets(&result.findings));
    out
}

/// The serde name of `verdict`.
const fn review_verdict(verdict: ReviewVerdict) -> &'static str {
    match verdict {
        ReviewVerdict::Pass => "pass",
        ReviewVerdict::ChangesRequired => "changes_required",
    }
}

/// The form of a `candidate`.
fn candidate_form(candidate: &CandidateData) -> String {
    let mut out = format!("**Pull request:** {}\n\n", candidate.pr);
    out.push_str(&format!("**Head:** {}\n\n", span(&candidate.head)));
    out.push_str(&format!("**Base:** {}\n\n", span(&candidate.base)));
    out.push_str(&format!(
        "**Plan revision:** {}\n\n",
        span(&candidate.plan_sha256)
    ));
    out.push_str(&format!("**Diff:** {}\n\n", span(&candidate.diff_sha256)));
    out.push_str(&fenced("diff", &candidate.diff));
    out
}

/// The form of a `pr_ref`.
fn pr_ref_form(pr_ref: &PrRefData) -> String {
    format!(
        "**Repository:** {}\n\n**Pull request:** {}\n\n**Head:** {}\n\n**Opened by run:** {}\n",
        inert(&pr_ref.repository),
        pr_ref.number,
        span(&pr_ref.head),
        span(&pr_ref.run)
    )
}

/// The form of a `refusal`.
fn refusal_form(refusal: &RefusalData) -> String {
    format!(
        "**Refusal:** {}\n\n{}",
        refusal_kind(refusal.kind),
        fenced("text", &refusal.content)
    )
}

/// The serde name of `kind`.
const fn refusal_kind(kind: RefusalKind) -> &'static str {
    match kind {
        RefusalKind::ChecksFailed => "checks_failed",
        RefusalKind::Conflict => "conflict",
        RefusalKind::ChangesRequested => "changes_requested",
    }
}

/// `text` cleaned by [`clean_output`] in a fenced block tagged `info`, its fence one backtick
/// longer than the cleaned text's longest backtick run, at least three, ending with LF.
fn fenced(info: &str, text: &str) -> String {
    let cleaned = clean_output(text);
    let fence = "`".repeat(fence_len(&cleaned));
    format!("{fence}{info}\n{cleaned}\n{fence}\n")
}

/// The form of a `verdict`.
fn verdict_form(verdict: &VerdictData) -> String {
    let mut out = envelope::lines(&verdict.envelope);
    out.push_str(&format!("- **Revision:** {}\n", span(&verdict.revision)));
    out
}

/// The form of an `approval_record`.
fn record_form(record: &ApprovalRecordData) -> String {
    let mut out = format!("**Action:** {}\n\n", inert(&record.call_path));
    out.push_str(&format!("**Outcome:** {}\n\n", inert(&record.outcome)));
    out.push_str(&format!("**Person:** {}\n\n", inert(&record.person)));
    out.push_str(&format!("**Mode:** {}\n\n", record.mode.name()));
    if let Some(threshold) = record.min_confidence {
        out.push_str(&format!("**Threshold:** {threshold}\n\n"));
    }
    out.push_str(&format!("**Subject:** {}\n", span(&record.subject)));
    out
}

/// The form of an `approval_package`.
fn package_form(package: &ApprovalPackageData) -> String {
    let mut out = package.text.clone();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    if package.bindings.is_empty() {
        out.push_str("\n**Binds:** None.\n");
        return out;
    }
    out.push_str("\n**Binds:**\n\n");
    for binding in &package.bindings {
        out.push_str(&format!(
            "- {} {}\n",
            inert(&binding.kind),
            span(&binding.sha256)
        ));
    }
    out
}

/// The form of a `result`.
fn result_form(result: &ResultData) -> String {
    let mut out = format!("**Status:** {}\n\n", status(result.status));
    if let Some(outcome) = &result.outcome {
        out.push_str(&format!("**Outcome:** {}\n\n", inert(outcome)));
    }
    if result.artefacts.is_empty() {
        out.push_str("**Artefacts:** None.\n");
        return out;
    }
    out.push_str("**Artefacts:**\n\n");
    for artefact in &result.artefacts {
        out.push_str(&format!(
            "- {} ({})\n",
            inert(&artefact.name),
            inert(&artefact.kind)
        ));
    }
    out
}

/// The serde name of `status`.
const fn status(status: ResultStatus) -> &'static str {
    match status {
        ResultStatus::Complete => "complete",
        ResultStatus::Failed => "failed",
        ResultStatus::Suspended => "suspended",
        ResultStatus::CannotProceed => "cannot_proceed",
    }
}

/// The form of an `access_request`.
fn access_request_form(data: &AccessRequestData) -> String {
    format!(
        "**Access:** {}\n\n**Purpose:** {}\n\n**Reason:** {}\n",
        inert(&data.access),
        inert(&data.purpose),
        inert(&data.reason)
    )
}

/// The form of a `gate_report`.
fn gate_report_form(data: &GateReportData) -> String {
    let mut out = format!(
        "**Round:** {}, at {}\n\n**Verdict:** {}: {} passed, {} failed, {} skipped\n\n",
        data.round,
        inert(&data.commit),
        verdict(data.verdict),
        data.passed,
        data.failed,
        data.skipped
    );
    if data.gates.is_empty() {
        out.push_str("**Gates:** None.\n");
        return out;
    }
    out.push_str("**Gates:**\n\n");
    for gate in &data.gates {
        out.push_str(&format!(
            "- {}: {}",
            inert(&gate.name),
            gate_status(gate.status)
        ));
        if let Some(message) = &gate.message {
            out.push_str(&format!(", {}", inert(message)));
        }
        out.push('\n');
    }
    for gate in &data.gates {
        if let Some(output) = &gate.output {
            out.push_str(&format!(
                "\n**Output of {}:**\n\n{}",
                inert(&gate.name),
                fenced("text", output)
            ));
        }
    }
    out
}

/// Text from outside, such as a gate's output, a diff, a refusal's content, a steer's text or a
/// floor hit's detail, as the lines a fenced block carries: split as [`str::lines`] splits it,
/// each line keeping its tabs and losing `\r` and every other character [`is_removed`] names,
/// joined by LF.
fn clean_output(output: &str) -> String {
    output
        .lines()
        .map(|line| {
            line.chars()
                .filter(|c| *c == '\t' || !is_removed(*c))
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The serde name of `verdict`.
const fn verdict(verdict: GateReportVerdict) -> &'static str {
    match verdict {
        GateReportVerdict::Passed => "passed",
        GateReportVerdict::Failed => "failed",
    }
}

/// The serde name of `status`.
const fn gate_status(status: GateReportStatus) -> &'static str {
    match status {
        GateReportStatus::Passed => "passed",
        GateReportStatus::Failed => "failed",
        GateReportStatus::Skipped => "skipped",
    }
}
