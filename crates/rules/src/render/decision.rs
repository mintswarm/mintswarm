//! The records the plane posts when it judges a command or a merge, or asks a person for their
//! review again, design #548 §7, and the readers of their markers.
//!
//! - [`Marker`] and [`read`]: the opening marker lines of every record, of which [`Marker`] is
//!   the only writer, written by [`Marker::lines`] and read back by [`read`] and [`answer_of`];
//!   `mintswarm_domain::corpus::KNOWN_MARKERS` lists the decision-record lines, and a test
//!   checks them against [`Marker`];
//! - [`record`]: the approval, changes request and rejection record of a plan, design or
//!   decomposition, which repeats the package's binding list right after its digest line,
//!   [`judged_record`]: the record of an approval under the maintainer's standing judged-80
//!   policy, and [`bound`], which reads what a record binds back: its binding list, or the one
//!   digest of a record without one;
//! - the stable lines, which code reads back in place of the wording around them:
//!   [`DecisionLine`], which [`record`] and [`judged_record`] write and [`decision_line`] reads, and [`RefusalLine`],
//!   which [`named_refusal`] and [`merge_refused`] write and [`refusal_line`] reads. Each is one
//!   JSON object in an HTML comment, with `<`, `>` and `@` escaped, so no value can close the
//!   comment or mention anyone;
//! - [`decided_by`]: who decided a record and when;
//! - [`refusal`], [`named_refusal`], [`help`], [`hint`] and [`pr_hint`]: the answers to a comment;
//! - [`set_back`]: the reply when a hand-set approval is set back to
//!   [`AWAITING_APPROVAL`](mintswarm_config::AWAITING_APPROVAL);
//! - [`merge_ready`] and [`merge_refused`]: the merge records on a pull request, for a head of
//!   40 or 64 lowercase hexadecimal characters only, and [`merge_ready_head`], which reads the
//!   head a merge-ready record names back;
//! - [`old_refusal`] and [`old_merge_refusal`]: the texts of refusals posted before they carried
//!   a stable line, for readers to compare those comments with;
//! - [`review_again`]: the comment that says why a person's review was requested again;
//! - [`shadow_line`] and [`decide_shadow`]: the maintainer's decision in a shadow record, in
//!   place of [`PENDING_DECISION`];
//! - [`decide_artifact`]: the maintainer's decision appended to the `Plan approval decision`
//!   record, every other byte kept.
//!
//! Each message's wording lives in its default template under `crates/rules/templates/messages/`,
//! which a project may replace with an edited one ([`message`](super::message)); the functions
//! here build each message's data and render it. Code writes every line the readers take (the
//! markers, the stable lines, the `- Package:` block, the `Head:` line) and every code span, and
//! the template places them. A reason reaches its template by name, with its values, and the
//! sentence the template writes is put in a [`span`] by code. Only the reader copies,
//! [`old_refusal`], [`old_merge_refusal`] and the sentence [`decided_by`] reads in a record
//! without a stable line, keep wording here.
//!
//! User text (a note, a reason, a login, a check name, a hint's token, a head) goes in a
//! [`span`] or, for the note, in a fence longer than any backtick run it holds, so it carries no
//! live mention and no marker the readers take. The readers look at the opening lines only, so
//! text further down never counts.
//! [`bound`] reads the lines right after the record's `- Package:` line, which come before the
//! note, so a binding list in a note never counts either.
//!
//! The bodies on a pull request ([`merge_ready`], [`merge_refused`], [`pr_hint`] and
//! [`review_again`]) never carry a `<!-- mintswarm: steer -->` line: on a pull request that line
//! withdraws an approval.

use mintswarm_domain::artefact::ArtefactKind;
use mintswarm_domain::ids::RevId;
pub use mintswarm_domain::records::Ruling;
use mintswarm_domain::records::{Decision, Json, MaintainerDecision};
use mintswarm_domain::tracker::{CheckState, Login, Review};
use serde_json::{Value, json};

use super::message::{Messages, Reason, Rendered, render_data, sentence};
use super::span;
use crate::command::{
    BINDINGS_CLOSE, BINDINGS_OPEN, BindingEntry, Command, Hint, PackageKind, binding_entry,
    binding_list,
};
use crate::json::{self, Style};
use crate::markdown::py_strip;
use crate::template::RenderFault;

/// The start of the shadow record's maintainer decision row, before its value.
macro_rules! decision_label {
    () => {
        "- **Maintainer decision:** "
    };
}

/// The shadow record's maintainer decision row while no decision is made: the line
/// [`decide_shadow`] replaces.
pub const PENDING_DECISION: &str = concat!(decision_label!(), "pending");

/// What opens a marker line, before its text.
const MARKER_OPEN: &str = "<!-- mintswarm: ";

/// What closes a marker line, after its text.
const MARKER_CLOSE: &str = " -->";

/// The second line of a decision record: it marks the record as a maintainer decision.
const STEER: &str = "<!-- mintswarm: steer -->";

/// The marker text of an answer, before the comment id.
const ANSWER: &str = "answer ";

/// The [`DecisionLine::policy`] of an approval the judged skills post under the maintainer's
/// standing policy.
pub const JUDGED_POLICY: &str = "judged-80";

/// The marker text of a decision's stable line, before its JSON object.
const DECIDED: &str = "decided ";

/// The marker text of a refusal's stable line, before its JSON object.
const REFUSED: &str = "refused ";

/// The marker text of a set-back, before the package comment id.
const SET_BACK: &str = "set-back ";

/// The marker text of a merge-ready record.
const MERGE_READY: &str = "merge ready";

/// The marker text of a merge refusal, before the head.
const MERGE_REFUSED: &str = "merge refused ";

/// The marker text of a comment on a repeated review request, before the dismissed review's id.
const REVIEW_AGAIN: &str = "review again ";

/// The fewest backticks of the note's fence.
const MIN_FENCE: usize = 3;

/// The opening marker of a record.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Marker {
    /// An approval, changes request or rejection record: `<!-- mintswarm: <kind> <ruling> -->`,
    /// the steer line, and `<!-- mintswarm: answer <id> -->` when the record answers a command
    /// comment.
    Decision {
        /// What was decided.
        kind: PackageKind,
        /// How it was decided.
        ruling: Ruling,
        /// The command comment the record answers; `None` for a value set by hand.
        answer: Option<u64>,
    },
    /// An answer to a comment: `<!-- mintswarm: answer <comment id> -->`.
    Answer(u64),
    /// A set-back of a package: `<!-- mintswarm: set-back <package comment id> -->`.
    SetBack(u64),
    /// A merge-ready record: `<!-- mintswarm: merge ready -->`.
    MergeReady,
    /// A merge refusal at a head: `<!-- mintswarm: merge refused <head sha> -->`.
    MergeRefused(RevId),
    /// A comment on a repeated review request, with the id of the dismissed review:
    /// `<!-- mintswarm: review again <review id> -->`.
    ReviewAgain(u64),
}

/// One marker line with `text` inside, ending in LF.
fn marker_line(text: &str) -> String {
    format!("{MARKER_OPEN}{text}{MARKER_CLOSE}\n")
}

impl Marker {
    /// The opening lines, each ending in LF: three for a decision with an answer, two for one
    /// without, one for every other marker.
    pub fn lines(&self) -> String {
        match self {
            Marker::Decision {
                kind,
                ruling,
                answer,
            } => {
                let mut out = marker_line(&format!("{} {}", kind.noun(), ruling.word()));
                out.push_str(STEER);
                out.push('\n');
                if let Some(id) = answer {
                    out.push_str(&marker_line(&format!("{ANSWER}{id}")));
                }
                out
            }
            Marker::Answer(id) => marker_line(&format!("{ANSWER}{id}")),
            Marker::SetBack(id) => marker_line(&format!("{SET_BACK}{id}")),
            Marker::MergeReady => marker_line(MERGE_READY),
            Marker::MergeRefused(head) => marker_line(&format!("{MERGE_REFUSED}{}", head.0)),
            Marker::ReviewAgain(id) => marker_line(&format!("{REVIEW_AGAIN}{id}")),
        }
    }
}

/// The text inside a stripped marker line.
fn marker_text(line: &str) -> Option<&str> {
    line.strip_prefix(MARKER_OPEN)?.strip_suffix(MARKER_CLOSE)
}

/// A decimal id with no sign and no leading zero.
fn id_of(text: &str) -> Option<u64> {
    let digits = !text.is_empty() && text.bytes().all(|c| c.is_ascii_digit());
    let leading_zero = text.len() > 1 && text.starts_with('0');
    if digits && !leading_zero {
        text.parse().ok()
    } else {
        None
    }
}

/// A head of 40 or 64 lowercase hexadecimal characters.
fn head_of(text: &str) -> Option<RevId> {
    let hex = text
        .bytes()
        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c));
    (hex && matches!(text.len(), 40 | 64)).then(|| RevId(text.to_owned()))
}

/// The kind and ruling a decision marker's text names.
fn decision_of(text: &str) -> Option<(PackageKind, Ruling)> {
    PackageKind::ALL.into_iter().find_map(|kind| {
        let ruling = text.strip_prefix(kind.noun())?.strip_prefix(' ')?;
        Ruling::ALL
            .into_iter()
            .find(|r| r.word() == ruling)
            .map(|r| (kind, r))
    })
}

/// The marker `body` opens with, or nothing.
///
/// CRLF becomes LF and each line is stripped; only the opening lines count. A decision marker
/// must be followed by the steer line exactly, and its third line is its answer only when the
/// whole line is an answer marker. Ids are decimal with no sign and no leading zero; a refused
/// head is 40 or 64 lowercase hexadecimal characters. Anything else is no marker.
pub fn read(body: &str) -> Option<Marker> {
    let text = body.replace("\r\n", "\n");
    let mut lines = text.split('\n').map(py_strip);
    let first = marker_text(lines.next()?)?;
    if let Some((kind, ruling)) = decision_of(first) {
        if lines.next()? != STEER {
            return None;
        }
        let answer = lines
            .next()
            .and_then(marker_text)
            .and_then(|text| text.strip_prefix(ANSWER))
            .and_then(id_of);
        return Some(Marker::Decision {
            kind,
            ruling,
            answer,
        });
    }
    if first == MERGE_READY {
        return Some(Marker::MergeReady);
    }
    if let Some(id) = first.strip_prefix(ANSWER) {
        return id_of(id).map(Marker::Answer);
    }
    if let Some(id) = first.strip_prefix(SET_BACK) {
        return id_of(id).map(Marker::SetBack);
    }
    if let Some(head) = first.strip_prefix(MERGE_REFUSED) {
        return head_of(head).map(Marker::MergeRefused);
    }
    if let Some(id) = first.strip_prefix(REVIEW_AGAIN) {
        return id_of(id).map(Marker::ReviewAgain);
    }
    None
}

/// The comment `body` answers: the id of an answer, or of a decision record with an answer.
pub fn answer_of(body: &str) -> Option<u64> {
    match read(body)? {
        Marker::Answer(id)
        | Marker::Decision {
            answer: Some(id), ..
        } => Some(id),
        _ => None,
    }
}

/// `value` as compact JSON for a stable line, with `<`, `>` and `@` escaped. They can stand only
/// inside a JSON string, so the escapes change no value.
fn inert_json(value: impl Into<Value>) -> String {
    value
        .into()
        .to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('@', "\\u0040")
}

/// The stable line of a decision record: who decided what, when, and under which policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionLine {
    /// How it was decided.
    pub ruling: Ruling,
    /// The login that decided.
    pub by: String,
    /// When, in RFC 3339.
    pub at: String,
    /// The delegated policy it was decided under; `None` for a person's own decision.
    pub policy: Option<String>,
}

impl DecisionLine {
    /// The line, ending in LF:
    /// `<!-- mintswarm: decided {"ruling":…,"by":…,"at":…,"policy":…} -->`.
    pub fn line(&self) -> String {
        marker_line(&format!(
            "{DECIDED}{{\"ruling\":{},\"by\":{},\"at\":{},\"policy\":{}}}",
            inert_json(self.ruling.word()),
            inert_json(self.by.as_str()),
            inert_json(self.at.as_str()),
            inert_json(self.policy.clone())
        ))
    }
}

/// What [`decision_line`] finds in a decision record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decided {
    /// There is no line in its place, as in a record posted before records carried it: only then
    /// may a reader take the record's sentence.
    Absent,
    /// The line is there but does not read, or disagrees with the marker: the comment is no
    /// record, whatever its sentence says.
    Unusable,
    /// The line.
    Read(DecisionLine),
}

/// The stable line of the decision record `body`; [`Decided::Absent`] when it is no decision
/// record.
///
/// CRLF becomes LF and each line is stripped. The line is looked for on line three, or on line
/// four when line three is an answer marker, and nowhere else, so a copy in a note never counts.
/// A line that opens as one is unusable unless it closes as a marker line, holds one JSON object
/// with the keys `ruling`, `by`, `at` and `policy` and no other, the first three strings that are
/// not empty and `policy` `null` or such a string, and names the marker's ruling. A missing
/// `policy` is unusable too: only an explicit `null` means a person.
pub fn decision_line(body: &str) -> Decided {
    let Some(Marker::Decision { ruling, .. }) = read(body) else {
        return Decided::Absent;
    };
    let text = body.replace("\r\n", "\n");
    let mut lines = text.split('\n').skip(2).map(py_strip).peekable();
    lines.next_if(|line| is_answer_line(line));
    let Some(rest) = lines
        .next()
        .and_then(|line| line.strip_prefix(MARKER_OPEN))
        .and_then(|rest| rest.strip_prefix(DECIDED))
    else {
        return Decided::Absent;
    };
    rest.strip_suffix(MARKER_CLOSE)
        .and_then(decision_object)
        .filter(|line| line.ruling == ruling)
        .map_or(Decided::Unusable, Decided::Read)
}

/// Whether a stripped `line` is an answer marker for a positive id of any length. The session's
/// shell readers find the stable line by the same form.
fn is_answer_line(line: &str) -> bool {
    marker_text(line)
        .and_then(|text| text.strip_prefix(ANSWER))
        .is_some_and(|id| {
            id.bytes().all(|c| c.is_ascii_digit()) && !id.is_empty() && !id.starts_with('0')
        })
}

/// The decision a stable line's JSON `text` holds, or nothing when it does not read. Each key is
/// checked by hand, since a derived reader would take a missing `policy` for `null`. Another key
/// is refused: the readers' JSON parsers differ on odd values, so none may hide under one.
fn decision_object(text: &str) -> Option<DecisionLine> {
    let value: Value = serde_json::from_str(text).ok()?;
    let value = value.as_object().filter(|keys| keys.len() == 4)?;
    let filled = |value: &Value| {
        value
            .as_str()
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    let word = filled(value.get("ruling")?)?;
    Some(DecisionLine {
        ruling: Ruling::ALL.into_iter().find(|r| r.word() == word)?,
        by: filled(value.get("by")?)?,
        at: filled(value.get("at")?)?,
        policy: match value.get("policy")? {
            Value::Null => None,
            policy => Some(filled(policy)?),
        },
    })
}

/// The stable line of a refusal: what it was refused for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefusalLine {
    /// The reasons' names, in the order they were found.
    pub reasons: Vec<String>,
    /// The names of the missing required CI checks, whole; empty for none.
    pub missing: Vec<String>,
}

impl RefusalLine {
    /// The line, ending in LF: `<!-- mintswarm: refused {"reasons":[…],"missing":[…]} -->`.
    pub fn line(&self) -> String {
        marker_line(&format!(
            "{REFUSED}{{\"reasons\":{},\"missing\":{}}}",
            inert_json(self.reasons.clone()),
            inert_json(self.missing.clone())
        ))
    }
}

/// The stable line of the refusal `body`, its second line; nothing when `body` is no answer or
/// merge refusal, or that line is none, as in a refusal posted before refusals carried it.
///
/// CRLF becomes LF and each line is stripped, as [`read`] does.
pub fn refusal_line(body: &str) -> Option<RefusalLine> {
    if !matches!(read(body)?, Marker::Answer(_) | Marker::MergeRefused(_)) {
        return None;
    }
    let text = body.replace("\r\n", "\n");
    let line = py_strip(text.split('\n').nth(1)?);
    let value: Value = serde_json::from_str(marker_text(line)?.strip_prefix(REFUSED)?).ok()?;
    let names = |key: &str| -> Option<Vec<String>> {
        value
            .get(key)?
            .as_array()?
            .iter()
            .map(|name| name.as_str().map(str::to_owned))
            .collect()
    };
    Some(RefusalLine {
        reasons: names("reasons")?,
        missing: names("missing")?,
    })
}

/// What a decision record is made of.
#[derive(Clone, Copy, Debug)]
pub struct Record<'a> {
    /// What was decided.
    pub kind: PackageKind,
    /// How it was decided.
    pub ruling: Ruling,
    /// The command comment the record answers; `None` for a value set by hand.
    pub answer: Option<u64>,
    /// Who decided.
    pub approver: &'a Login,
    /// When, in RFC 3339, as a comment's `created_at`.
    pub time: &'a str,
    /// The approval package's URL.
    pub package_url: &'a str,
    /// The digest the package binds, as 64 lowercase hexadecimal characters.
    pub sha256: &'a str,
    /// The package's binding list, repeated right after the digest line; empty for none.
    pub entries: &'a [BindingEntry],
    /// The note the command comment carries; blank for none.
    pub note: &'a str,
}

/// The longest run of backticks in `text`.
fn longest_backtick_run(text: &str) -> usize {
    text.split(|c| c != '`').map(str::len).max().unwrap_or(0)
}

/// The note in its fence, as a record's data holds it, without a line end: the note, CRLF made
/// LF, in a backtick fence one longer than its longest backtick run and at least [`MIN_FENCE`]
/// long; `None` for a blank note.
fn note_fence(note: &str) -> Option<String> {
    if py_strip(note).is_empty() {
        return None;
    }
    let note = note.replace("\r\n", "\n");
    let fence = "`".repeat((longest_backtick_run(&note) + 1).max(MIN_FENCE));
    let newline = if note.ends_with('\n') { "" } else { "\n" };
    Some(format!("{fence}\n{note}{newline}{fence}"))
}

/// What opens the line that names the package in a decision record.
const PACKAGE_LINE: &str = "- Package: ";

/// `text` without its one trailing LF, as a block of a message's data.
fn block(mut text: String) -> String {
    if text.ends_with('\n') {
        text.pop();
    }
    text
}

/// The `- Package:` line, the digest line of `kind` binding `sha256`, and the binding list of
/// `entries` right after it, nothing for none: the block [`bound`] reads.
fn package_block(kind: PackageKind, url: &str, sha256: &str, entries: &[BindingEntry]) -> String {
    block(format!(
        "{PACKAGE_LINE}{url}\n- {}\n{}",
        kind.digest_line(sha256),
        binding_list(entries)
    ))
}

/// The ruling as the record's sentence writes it: its word with spaces for underscores, such as
/// `changes requested`.
fn ruling_words(ruling: Ruling) -> String {
    ruling.word().replace('_', " ")
}

/// The approval, changes request or rejection record, rendered by `record.md`: the [`Marker::Decision`] lines
/// and the [`DecisionLine`] of a person's decision, the ruling with the approver and time, the
/// package's URL and digest line with the binding list right after it as [`binding_list`]
/// renders it, nothing for none, and the note.
pub fn record(messages: &Messages, record: &Record<'_>) -> Result<Rendered, RenderFault> {
    let marker = Marker::Decision {
        kind: record.kind,
        ruling: record.ruling,
        answer: record.answer,
    };
    let line = DecisionLine {
        ruling: record.ruling,
        by: record.approver.0.clone(),
        at: record.time.to_owned(),
        policy: None,
    };
    let data = json!({
        "markers": block(format!("{}{}", marker.lines(), line.line())),
        "label": record.kind.label(),
        "ruling": ruling_words(record.ruling),
        "approver": span(&record.approver.0),
        "time": span(record.time),
        "package": package_block(record.kind, record.package_url, record.sha256, record.entries),
        "note": note_fence(record.note),
    });
    messages.render("record", |set| render_data(set, "record", data.clone()))
}

/// What a record of an approval under the maintainer's standing judged-80 policy is made of.
#[derive(Clone, Copy, Debug)]
pub struct JudgedRecord<'a> {
    /// What was approved: a plan or a decomposition.
    pub kind: PackageKind,
    /// The keeper's login, which records the approval.
    pub keeper: &'a str,
    /// When, in RFC 3339.
    pub time: &'a str,
    /// The URL of what the record names as its package.
    pub package_url: &'a str,
    /// The digest it binds, as 64 lowercase hexadecimal characters.
    pub sha256: &'a str,
    /// The assessment's band and confidence, as the judged skills show them.
    pub confidence: &'a str,
    /// The assessment's URL.
    pub assessment_url: &'a str,
    /// The shadow record's URL, for a plan.
    pub shadow_url: Option<&'a str>,
    /// Whether the plan's experimental exemption applies.
    pub exemption: bool,
}

/// The record of an approval under the maintainer's standing judged-80 policy, rendered by
/// `judged-record.md`: the [`Marker::Decision`] lines with no answer, the [`DecisionLine`] of the
/// keeper under [`JUDGED_POLICY`], the sentence, the package's URL and digest line, which binds
/// only its digest, the experimental exemption when it applies, and the judgement's line.
pub fn judged_record(
    messages: &Messages,
    record: &JudgedRecord<'_>,
) -> Result<Rendered, RenderFault> {
    let marker = Marker::Decision {
        kind: record.kind,
        ruling: Ruling::Approved,
        answer: None,
    };
    let line = DecisionLine {
        ruling: Ruling::Approved,
        by: record.keeper.to_owned(),
        at: record.time.to_owned(),
        policy: Some(JUDGED_POLICY.to_owned()),
    };
    let data = json!({
        "markers": block(format!("{}{}", marker.lines(), line.line())),
        "kind": record.kind.noun(),
        "label": record.kind.label(),
        "keeper": span(record.keeper),
        "time": span(record.time),
        "package": package_block(record.kind, record.package_url, record.sha256, &[]),
        "confidence": record.confidence,
        "assessment_url": record.assessment_url,
        "shadow_url": record.shadow_url,
        "exemption": record.exemption,
    });
    messages.render("judged-record", |set| {
        render_data(set, "judged-record", data.clone())
    })
}

/// The person who decided the decision record `body` and when; nothing when it is no decision
/// record, or it was decided under a policy.
///
/// Both come from the record's [`DecisionLine`], and an unusable one gives nothing. Only a record
/// without the line, posted before records carried it, is read by its sentence.
pub fn decided_by(body: &str) -> Option<(Login, String)> {
    let Marker::Decision { kind, ruling, .. } = read(body)? else {
        return None;
    };
    match decision_line(body) {
        Decided::Read(line) => {
            return line.policy.is_none().then_some((Login(line.by), line.at));
        }
        Decided::Unusable => return None,
        Decided::Absent => {}
    }
    let opening = format!("**{} {}** by `", kind.label(), ruling_words(ruling));
    let text = body.replace("\r\n", "\n");
    let line = text
        .split('\n')
        .find_map(|line| py_strip(line).strip_prefix(&opening))?;
    let (login, time) = line.strip_suffix("`.")?.split_once("` at `")?;
    Some((Login(login.to_owned()), time.to_owned()))
}

/// What a decision record binds, as [`bound`] reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Bound {
    /// The record repeats its package's binding list: every artefact the decision binds.
    Listed(Vec<BindingEntry>),
    /// A record without a binding list, such as one posted before records carried it: it binds
    /// only the one digest of its digest line.
    DigestOnly {
        /// The kind of the package's main artefact.
        kind: ArtefactKind,
        /// The digest the digest line binds, as 64 lowercase hexadecimal characters.
        sha256: String,
    },
}

impl Bound {
    /// The number of the `decision` entry; `None` for a list without one and for a record that
    /// binds only its digest.
    pub fn decision_number(&self) -> Option<u64> {
        match self {
            Bound::Listed(entries) => entries
                .iter()
                .find(|entry| entry.kind == ArtefactKind::Decision)
                .map(|entry| entry.number),
            Bound::DigestOnly { .. } => None,
        }
    }
}

/// What the decision record `body` binds, or nothing when it is no decision record or its lines
/// do not read.
///
/// CRLF becomes LF and each line is stripped. The record must open with a [`Marker::Decision`];
/// its digest line is the line right after its first `- Package:` line, and must be `- `, the
/// kind's label, ` sha256: ` and 64 lowercase hexadecimal characters. When the next line opens a
/// binding list, the record binds its entries, each read as a package's entry is: at most one per
/// kind, and one of the package's own kind whose sha256 is the digest line's; a list that does not
/// read so gives nothing. Otherwise the record binds only the digest. Nothing under the list, the
/// note included, counts.
pub fn bound(body: &str) -> Option<Bound> {
    let Marker::Decision { kind, .. } = read(body)? else {
        return None;
    };
    let text = body.replace("\r\n", "\n");
    let lines: Vec<&str> = text.split('\n').map(py_strip).collect();
    let at = lines
        .iter()
        .position(|line| line.starts_with(PACKAGE_LINE))?;
    let sha256 = lines
        .get(at + 1)?
        .strip_prefix("- ")?
        .strip_prefix(&kind.digest_line(""))
        .filter(|hex| {
            hex.len() == 64
                && hex
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        })?
        .to_owned();
    let main = kind.artefact_kind();
    if lines.get(at + 2) != Some(&BINDINGS_OPEN) {
        return Some(Bound::DigestOnly { kind: main, sha256 });
    }
    let close = (at + 3..lines.len()).find(|&index| lines[index] == BINDINGS_CLOSE)?;
    let mut entries: Vec<BindingEntry> = Vec::new();
    for (index, line) in lines.iter().enumerate().take(close).skip(at + 3) {
        let entry = binding_entry(line, index + 1).ok()?;
        if entries.iter().any(|other| other.kind == entry.kind) {
            return None;
        }
        entries.push(entry);
    }
    entries
        .iter()
        .any(|entry| entry.kind == main && entry.sha256 == sha256)
        .then_some(Bound::Listed(entries))
}

/// The answer `marker` with the reason's sentence, as `reason.md` writes it, in a [`span`],
/// rendered by `refusal.md`.
fn refusal_with(
    messages: &Messages,
    marker: String,
    reason: &Reason,
) -> Result<Rendered, RenderFault> {
    messages.render("refusal", |set| {
        let said = sentence(set, "reason", reason.data())?;
        render_data(
            set,
            "refusal",
            json!({ "marker": block(marker.clone()), "reason": span(&said) }),
        )
    })
}

/// The sentence `reason.md` writes for `reason`, decoded and trimmed, as the evaluation report
/// and the logs give it.
///
/// # Errors
///
/// When the default template does not render.
pub fn reason_sentence(messages: &Messages, reason: &Reason) -> Result<Rendered, RenderFault> {
    messages.render("reason", |set| {
        sentence(set, "reason", reason.data()).map(|said| said.trim().to_owned())
    })
}

/// The answer to a command that is not carried out for `reason`, rendered by `refusal.md`.
pub fn refusal(messages: &Messages, answer: u64, reason: &Reason) -> Result<Rendered, RenderFault> {
    refusal_with(messages, Marker::Answer(answer).lines(), reason)
}

/// The [`refusal`] of a reason that code reads back, with the [`RefusalLine`] holding the
/// reason's name right after the marker.
pub fn named_refusal(
    messages: &Messages,
    answer: u64,
    reason: &Reason,
) -> Result<Rendered, RenderFault> {
    let line = RefusalLine {
        reasons: vec![reason.name().to_owned()],
        missing: Vec::new(),
    };
    refusal_with(
        messages,
        format!("{}{}", Marker::Answer(answer).lines(), line.line()),
        reason,
    )
}

/// The text of a named refusal posted before it carried a [`RefusalLine`]. It is a fixed copy
/// of comments that exist, not of what is posted now: a change of wording belongs in
/// `refusal.md`, never here.
pub fn old_refusal(answer: u64, reason: &str) -> String {
    format!(
        "{}\nNot done: {}\n",
        Marker::Answer(answer).lines(),
        span(reason)
    )
}

/// The data `commands-or-none.md` and `commands.md` take: `kind`, the noun of the approval
/// awaited, null for none, and `commands`, each [`Command`] by its name and word.
pub(crate) fn commands_data(kind: Option<PackageKind>) -> Value {
    json!({
        "kind": kind.map(PackageKind::noun),
        "commands": Command::ALL
            .iter()
            .map(|command| json!({ "name": format!("{command:?}"), "word": command.word() }))
            .collect::<Vec<_>>(),
    })
}

/// `data`, an object, with `more`'s keys added.
fn with(mut data: Value, more: Value) -> Value {
    if let (Value::Object(data), Value::Object(more)) = (&mut data, more) {
        data.extend(more);
    }
    data
}

/// The answer to `help`, rendered by `help.md`: the Commands section of the approval the issue
/// awaits, if any.
pub fn help(
    messages: &Messages,
    answer: u64,
    kind: Option<PackageKind>,
) -> Result<Rendered, RenderFault> {
    let data = with(
        commands_data(kind),
        json!({ "marker": block(Marker::Answer(answer).lines()) }),
    );
    messages.render("help", |set| render_data(set, "help", data.clone()))
}

/// The answer to a near miss, rendered by `hint.md`: the hint, with a token that is not a
/// command in a [`span`], then what [`help`] writes for `kind`.
pub fn hint(
    messages: &Messages,
    answer: u64,
    hint: &Hint,
    kind: Option<PackageKind>,
) -> Result<Rendered, RenderFault> {
    let said = match hint {
        Hint::NotACommand(token) => {
            json!({ "name": "NotACommand", "token": span(token), "command": null })
        }
        Hint::DidYouMean(command) => {
            json!({ "name": "DidYouMean", "token": null, "command": command.word() })
        }
    };
    let data = with(
        commands_data(kind),
        json!({ "marker": block(Marker::Answer(answer).lines()), "hint": said }),
    );
    messages.render("hint", |set| render_data(set, "hint", data.clone()))
}

/// The answer to an approve command on a pull request, rendered by `pr-hint.md`: a pull request
/// is approved by a review, given on `review_url`, the pull request's files page.
pub fn pr_hint(
    messages: &Messages,
    answer: u64,
    review_url: &str,
) -> Result<Rendered, RenderFault> {
    let data = json!({
        "marker": block(Marker::Answer(answer).lines()),
        "approve": Command::Approve.word(),
        "review_url": review_url,
    });
    messages.render("pr-hint", |set| render_data(set, "pr-hint", data.clone()))
}

/// The reply when a hand-set approval of the package in comment `package_comment_id` is set
/// back to [`AWAITING_APPROVAL`](mintswarm_config::AWAITING_APPROVAL), rendered by `set-back.md`
/// with the sentence `reason.md` writes for `reason` and how to approve.
pub fn set_back(
    messages: &Messages,
    package_comment_id: u64,
    reason: &Reason,
) -> Result<Rendered, RenderFault> {
    messages.render("set-back", |set| {
        let said = sentence(set, "reason", reason.data())?;
        render_data(
            set,
            "set-back",
            json!({
                "marker": block(Marker::SetBack(package_comment_id).lines()),
                "state": mintswarm_config::AWAITING_APPROVAL,
                "reason": span(&said),
                "approve": Command::Approve.word(),
            }),
        )
    })
}

/// Whether `head` is 40 or 64 lowercase hexadecimal characters, the heads [`read`] takes back.
fn is_head(head: &RevId) -> bool {
    head_of(&head.0).is_some()
}

/// The merge-ready record at `head`, rendered by `merge-ready.md`: the head, one line per
/// approving review, then the checks, one line each, in a `<details>` block summarised as
/// `Checks (N)`, with no block when there are no checks; nothing when `head` is not 40 or 64
/// lowercase hexadecimal characters.
pub fn merge_ready(
    messages: &Messages,
    head: &RevId,
    reviews: &[Review],
    checks: &[CheckState],
) -> Option<Result<Rendered, RenderFault>> {
    if !is_head(head) {
        return None;
    }
    let data = json!({
        "marker": block(Marker::MergeReady.lines()),
        "head_line": format!("{HEAD_LINE}{}", span(&head.0)),
        "reviews": reviews
            .iter()
            .map(|review| json!({ "author": span(&review.author.0), "url": review.url }))
            .collect::<Vec<_>>(),
        "checks": checks
            .iter()
            .map(|check| json!({
                "name": span(&check.name),
                "conclusion": span(check.conclusion.as_deref().unwrap_or("pending")),
            }))
            .collect::<Vec<_>>(),
    });
    Some(messages.render("merge-ready", |set| {
        render_data(set, "merge-ready", data.clone())
    }))
}

/// What opens the head line of a merge-ready record, before the head's span.
const HEAD_LINE: &str = "Head: ";

/// The head a merge-ready record names: the head of `body` when [`read`] takes it as
/// [`Marker::MergeReady`] and its first line after the marker that is not blank is the `Head:`
/// line, holding a head of 40 or 64 lowercase hexadecimal characters in a code span; nothing for
/// any other body.
pub fn merge_ready_head(body: &str) -> Option<RevId> {
    if read(body)? != Marker::MergeReady {
        return None;
    }
    let text = body.replace("\r\n", "\n");
    let line = text
        .split('\n')
        .map(py_strip)
        .skip(1)
        .find(|line| !line.is_empty())?;
    head_of(
        line.strip_prefix(HEAD_LINE)?
            .strip_prefix('`')?
            .strip_suffix('`')?,
    )
}

/// The merge refusal at `head`, rendered by `merge-refused.md`: the `line` that code compares,
/// then one line per reason of `line`, the sentence `merge-reason.md` writes for its name in a
/// [`span`], the missing check names after a missing required CI check; nothing when `head` is not
/// 40 or 64 lowercase hexadecimal characters, so the marker line carries no text but the head.
pub fn merge_refused(
    messages: &Messages,
    head: &RevId,
    line: &RefusalLine,
) -> Option<Result<Rendered, RenderFault>> {
    if !is_head(head) {
        return None;
    }
    let marker = block(format!(
        "{}{}",
        Marker::MergeRefused(head.clone()).lines(),
        line.line()
    ));
    Some(messages.render("merge-refused", |set| {
        let reasons = line
            .reasons
            .iter()
            .map(|name| {
                sentence(
                    set,
                    "merge-reason",
                    json!({ "name": name, "missing": line.missing }),
                )
                .map(|said| span(&said))
            })
            .collect::<Result<Vec<_>, _>>()?;
        render_data(
            set,
            "merge-refused",
            json!({ "marker": marker, "head": span(&head.0), "reasons": reasons }),
        )
    }))
}

/// The text of a merge refusal posted before it carried a [`RefusalLine`]; nothing for a head
/// it refuses. Like [`old_refusal`], it is a fixed copy of comments that exist: a change of
/// wording belongs in `merge-refused.md` and `merge-reason.md`, never here.
pub fn old_merge_refusal(head: &RevId, reasons: &[&str]) -> Option<String> {
    if !is_head(head) {
        return None;
    }
    let mut out = Marker::MergeRefused(head.clone()).lines();
    out.push_str(&format!("\nNot merged at head {}:\n\n", span(&head.0)));
    for reason in reasons {
        out.push_str(&format!("- {}\n", span(reason)));
    }
    Some(out)
}

/// The comment that says why the review of `login` was requested again, rendered by
/// `review-again.md`: their approval, the review of id `review`, given at the commit `approved`,
/// was dismissed, by the push of the commit `dismissing` when a push dismissed it.
pub fn review_again(
    messages: &Messages,
    review: u64,
    login: &Login,
    approved: Option<&RevId>,
    dismissing: Option<&RevId>,
) -> Result<Rendered, RenderFault> {
    let data = json!({
        "marker": block(Marker::ReviewAgain(review).lines()),
        "login": span(&login.0),
        "approved": approved.map(|commit| span(&commit.0)),
        "dismissing": dismissing.map(|commit| span(&commit.0)),
    });
    messages.render("review-again", |set| {
        render_data(set, "review-again", data.clone())
    })
}

/// Whether the maintainer's ruling agrees with the judged decision: an approval with `auto`, a
/// rejection with `human`; a changes request agrees with neither.
pub fn agrees(ruling: Ruling, judged: Decision) -> bool {
    matches!(
        (ruling, judged),
        (Ruling::Approved, Decision::Auto) | (Ruling::Rejected, Decision::Human)
    )
}

/// The shadow record's maintainer decision row once decided, without a line end.
pub fn shadow_line(ruling: Ruling, judged: Decision, record_url: &str) -> String {
    format!(
        concat!(
            decision_label!(),
            "{} · agrees with judged_decision: {} · [record]({})"
        ),
        ruling.word(),
        if agrees(ruling, judged) { "yes" } else { "no" },
        record_url
    )
}

/// `shadow` with its one [`PENDING_DECISION`] line replaced by [`shadow_line`], a trailing `\r`
/// kept and every other byte unchanged; nothing when there is no such line or more than one.
pub fn decide_shadow(
    shadow: &str,
    ruling: Ruling,
    judged: Decision,
    record_url: &str,
) -> Option<String> {
    let pieces: Vec<&str> = shadow.split_inclusive('\n').collect();
    let content = |piece: &str| -> usize {
        let line = piece.strip_suffix('\n').unwrap_or(piece);
        line.strip_suffix('\r').unwrap_or(line).len()
    };
    let mut pending = pieces
        .iter()
        .enumerate()
        .filter(|(_, piece)| piece[..content(piece)] == *PENDING_DECISION);
    let (index, _) = pending.next()?;
    if pending.next().is_some() {
        return None;
    }
    let mut out = String::with_capacity(shadow.len());
    for (i, piece) in pieces.iter().enumerate() {
        if i == index {
            out.push_str(&shadow_line(ruling, judged, record_url));
            out.push_str(&piece[content(piece)..]);
        } else {
            out.push_str(piece);
        }
    }
    Some(out)
}

/// The key of the maintainer's decision in a decision record.
const MAINTAINER_KEY: &str = "maintainer";

/// What [`decide_artifact`] makes of a decision record's body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArtifactDecision {
    /// The body with the maintainer's decision appended as its last key.
    Written(String),
    /// The record already holds a maintainer's decision; nothing is written.
    AlreadyDecided,
    /// The body does not parse as strict JSON, or parses to something other than an object.
    NotJsonObject,
    /// The body is a JSON object but not in Python's disk form (`indent=2, ensure_ascii=False`),
    /// so appending would rewrite other bytes.
    NotCanonical,
}

/// The decision record `body` with `maintainer` appended as its last key, in Python's disk form
/// and with the body's final newline, or its absence, kept.
///
/// The body is read as a generic JSON tree, so a record of any version is taken, and written
/// only when re-rendering the unchanged tree gives the body back, ignoring a final newline:
/// every byte but the new member then stays.
pub fn decide_artifact(body: &str, maintainer: &MaintainerDecision) -> ArtifactDecision {
    let Ok(Json::Object(mut entries)) = json::read(body) else {
        return ArtifactDecision::NotJsonObject;
    };
    if entries.iter().any(|(key, _)| key == MAINTAINER_KEY) {
        return ArtifactDecision::AlreadyDecided;
    }
    let (text, newline) = match body.strip_suffix('\n') {
        Some(text) => (text, "\n"),
        None => (body, ""),
    };
    if json::dumps(&Json::Object(entries.clone()), Style::DISK) != text {
        return ArtifactDecision::NotCanonical;
    }
    // A decision of strings and a bool always serialises; a failure leaves the body alone.
    let Ok(member) = json::to_json(maintainer) else {
        return ArtifactDecision::NotCanonical;
    };
    entries.push((MAINTAINER_KEY.to_owned(), member));
    let mut out = json::dumps(&Json::Object(entries), Style::DISK);
    out.push_str(newline);
    ArtifactDecision::Written(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn malformed_ids_are_no_marker() {
        for id in [
            "+1",
            "01",
            "1 2",
            "",
            "-1",
            "1a",
            " 1",
            "18446744073709551616",
        ] {
            assert_eq!(read(&marker_line(&format!("answer {id}"))), None, "{id:?}");
            assert_eq!(
                read(&marker_line(&format!("set-back {id}"))),
                None,
                "{id:?}"
            );
        }
        assert_eq!(
            read("<!-- mintswarm: answer 0 -->"),
            Some(Marker::Answer(0))
        );
    }

    #[test]
    fn a_short_or_upper_case_head_is_no_marker() {
        for head in [
            &HEAD[..39],
            &HEAD[..12],
            &HEAD.to_uppercase(),
            &format!("{HEAD}0"),
        ] {
            let line = marker_line(&format!("merge refused {head}"));
            assert_eq!(read(&line), None, "{head:?}");
        }
        assert_eq!(
            read(&marker_line(&format!("merge refused {HEAD}"))),
            Some(Marker::MergeRefused(RevId(HEAD.to_owned())))
        );
    }

    #[test]
    fn a_decision_needs_its_steer_line() {
        assert_eq!(read("<!-- mintswarm: plan approved -->\n"), None);
        assert_eq!(read("<!-- mintswarm: plan approved -->"), None);
        assert_eq!(
            read("<!-- mintswarm: plan approved -->\n<!-- mintswarm: answer 3 -->\n"),
            None
        );
        assert_eq!(
            read("<!-- mintswarm: plan approved -->\n<!-- mintswarm: steer -->"),
            Some(Marker::Decision {
                kind: PackageKind::Plan,
                ruling: Ruling::Approved,
                answer: None,
            })
        );
    }

    #[test]
    fn a_malformed_third_line_is_no_answer() {
        for third in [
            "<!-- mintswarm: answer 01 -->",
            "<!-- mintswarm: answer 3 --> and more",
            "answer 3",
        ] {
            let body = format!(
                "<!-- mintswarm: design rejected -->\n<!-- mintswarm: steer -->\n{third}\n"
            );
            assert_eq!(
                read(&body),
                Some(Marker::Decision {
                    kind: PackageKind::Design,
                    ruling: Ruling::Rejected,
                    answer: None,
                }),
                "{third:?}"
            );
            assert_eq!(answer_of(&body), None);
        }
    }

    #[test]
    fn unknown_markers_are_none() {
        for body in [
            "<!-- mintswarm: plan accepted -->\n<!-- mintswarm: steer -->",
            "<!-- mintswarm: plan approval package -->",
            "<!-- mintswarm: steer -->",
            "<!-- mintswarm: merge ready  -->",
            "text\n<!-- mintswarm: answer 1 -->",
            "",
        ] {
            assert_eq!(read(body), None, "{body:?}");
        }
    }

    #[test]
    fn the_fence_outruns_every_backtick_run() {
        assert_eq!(longest_backtick_run("a ``b`` ````` c"), 5);
        assert_eq!(longest_backtick_run("none"), 0);
        assert_eq!(note_fence("x").as_deref(), Some("```\nx\n```"));
        assert_eq!(
            note_fence("a ````b").as_deref(),
            Some("`````\na ````b\n`````")
        );
        assert_eq!(note_fence(" \r\n\t"), None);
    }
}
