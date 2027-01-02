//! A stage's reply: its one output document, opened by the frontmatter whose header is the stage
//! result, captured from the final reply.
//!
//! [`capture`] applies the rules of "Returning the output" in `.mintswarm/stages.md` without any
//! I/O. It finds the one document block, refuses an `msw-result` block, a wrapper fence, an
//! unclosed code fence and a data fence, reads the frontmatter with [`crate::frontmatter::read`]
//! and runs the question checks and the status rule of [`check::stage_questions`] on its header. It
//! gives either the document in the [`canonical`] form, frontmatter included, with the result
//! record built from the header, or a [`Fault`] naming the rule broken, quoted from `stages.md`.
//! [`capture_transcript`] first selects the reply from a Claude Code transcript.
//!
//! Lines are split at LF only, and a trailing CR is ignored when matching. The saved document is in
//! the [`canonical`] form, which drops every CR that ends a line. The record is the header as a
//! [`StageResult`] in serde naming, with the stage round and the output path the caller gives,
//! and the document's kind and the sha256 of its canonical bytes; [`read_record`] reads it back.
//! Rule texts are quoted verbatim from `.mintswarm/stages.md`.
//!
//! A code fence is a line of three or more backticks after any leading spaces, with an info string
//! that holds no backtick; it closes at the next line of at least as many backticks and nothing
//! else. The info string's first word is the fence's tag.
//!
//! [`check_expected`] adds what a saver cannot check, because it does not know the stage: the
//! `artefact`, the output path and a `failed` outcome's `reason`. The runner calls it after
//! [`capture`].
//!
//! [`harvest`] reads the same transcripts for the run harvest: each message's model, times and
//! usage, the tool uses and the declared phases, from which [`crate::run_facts`] builds a stage
//! run's spans.
//!
//! Writing the files, the exit codes and the command line belong to the caller.

pub mod harvest;
mod pyjson;
mod transcript;

use mintswarm_domain::ArtefactKind;
use mintswarm_domain::records::Json;
use mintswarm_proto::check;
use mintswarm_proto::frontmatter::artefact_kind;
use mintswarm_proto::runner::v1::{StageOutput, StageResult, StageStatus};
use mintswarm_proto::serde_naming::{self, Read};

use crate::binding::digest;
use crate::frontmatter::{self, ReadError};
use crate::json::{self, Style};
use crate::markdown::py_strip;

pub use transcript::{Selected, TranscriptCapture, capture_transcript};

/// The file every rule is quoted from.
pub const STAGES: &str = ".mintswarm/stages.md";

/// The rules of "Returning the output" in `.mintswarm/stages.md`, verbatim, by the name a
/// [`Fault`] gives them.
pub const RULES: &[(&str, &str)] = &[
    (
        "rule 1",
        "The opening line is N backticks immediately followed by `markdown`, at the start of the \
         line with no indentation; N is at least 4. Trailing whitespace is allowed, nothing else.",
    ),
    (
        "rule 2",
        "The closing line is exactly N backticks at the start of the line, optionally followed by \
         whitespace.",
    ),
    (
        "rule 3",
        "N is greater than the longest run of backticks that starts any line of the document, \
         ignoring leading spaces. That is 4 for most documents, and 5 when the document contains \
         a four-backtick block, for example one quoting the decompose or review template.",
    ),
    (
        "rule 4",
        "The document opens with its frontmatter: its first line is exactly `---`, and the \
         frontmatter ends at the next line that is exactly `---`. The runner saves the lines \
         strictly between the opening and closing lines in the canonical form: UTF-8, LF line \
         endings and exactly one final newline.",
    ),
    (
        "rule 5",
        "The frontmatter is YAML that reads as its kind's: the keys of \"Frontmatter header\" \
         below, with `artefact` naming the kind, and no other key. No value holds a line break.",
    ),
    (
        "rule 6",
        "The reply contains exactly one such block, and no `msw-result` block. Lines inside it \
         are part of the document, never the start of another block. A few lines of text may \
         come before the document block; text after its closing line is ignored.",
    ),
    (
        "rule 7",
        "No code fence is open when the document block opens: the document is never wrapped in \
         another fence, such as a `text` fence copied from a template.",
    ),
    (
        "rule 8",
        "Every code fence that opens inside the document closes inside it.",
    ),
    (
        "rule 9",
        "No code fence inside the document is tagged `msw-result` or with the name of an \
         artefact kind: the stage result and its questions go in the frontmatter, never in a \
         fenced block.",
    ),
];

/// The last sentence of "Questions" in `.mintswarm/stages.md`, verbatim: the rule quoted when the
/// frontmatter's questions or status break the checks.
pub const CONTENT_RULE: &str = "The frontmatter's `questions` pass every check in this section, \
                                and its `status` follows the status rule; both savers list every \
                                violation at once and save nothing until all are fixed.";

/// The frontmatter header template of "Frontmatter header" in `.mintswarm/stages.md`, verbatim,
/// with its four required keys: the rule [`check_expected`] quotes.
pub const EXPECTED_RULE: &str = "The frontmatter header is the stage result. Its keys are:

```yaml
status: complete          # complete | needs_input | failed
artefact: analysis        # the kind of the document you return, one value of the closed ArtefactKind set: analysis | design | plan | decomposition | assessment | handoff | address | gates | review | landing | decision | merge_triage | external_triage | memory_assessment
questions: []             # the open questions and assumptions (see Questions); [] when none
reason: \"\"                # failed: why, in one sentence
```";

/// The rule name of the faults [`check_expected`] gives.
pub const EXPECTED: &str = "Frontmatter header";

/// The rule name of the question-check and status-rule faults.
pub const QUESTIONS: &str = "Questions";

/// The rule text [`RULES`] gives `rule`.
fn rule_text(rule: &str) -> &'static str {
    RULES
        .iter()
        .find(|(name, _)| *name == rule)
        .map_or("", |(_, text)| text)
}

/// Why a reply cannot be saved: the fault, and the rule it breaks with that rule's text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    /// What is wrong, naming the line where there is one; may span several lines.
    pub fault: String,
    /// `rule 1` to `rule 9`, [`QUESTIONS`] or [`EXPECTED`].
    pub rule: &'static str,
    /// The rule quoted verbatim from `.mintswarm/stages.md`.
    pub quote: &'static str,
}

impl Fault {
    fn new(fault: impl Into<String>, rule: &'static str) -> Fault {
        Fault {
            fault: fault.into(),
            rule,
            quote: rule_text(rule),
        }
    }

    /// A list of violations under `rule`, quoting `quote`.
    fn violations(violations: &[String], rule: &'static str, quote: &'static str) -> Fault {
        let count = violations.len();
        let plural = if count > 1 { "s" } else { "" };
        let listed: Vec<String> = violations.iter().map(|v| format!("- {v}")).collect();
        Fault {
            fault: format!(
                "the frontmatter has {count} violation{plural}:\n{}",
                listed.join("\n")
            ),
            rule,
            quote,
        }
    }

    /// The fault and the rule it breaks, as the savers print it after `save-output: `.
    pub fn explain(&self) -> String {
        format!(
            "{}\nbreaks {} of {STAGES}: {}",
            self.fault, self.rule, self.quote
        )
    }
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.explain())
    }
}

impl std::error::Error for Fault {}

/// A reply that follows the rules: what a saver saves for it.
#[derive(Clone, Debug, PartialEq)]
pub struct Capture {
    /// The document: the lines strictly between the fences, frontmatter included, in the
    /// [`canonical`] form.
    pub document: String,
    /// The frontmatter header, with the stage round and the document's kind, path and sha256.
    pub outcome: StageResult,
    /// The result record: the outcome in serde naming, every key present, as
    /// `json.dumps(indent=2, ensure_ascii=False)` writes it, with a final newline. Its keys
    /// follow the declaration order of each message's fields, except `round`, which follows
    /// `artefact`.
    pub record: String,
    /// The document's length in characters (code points).
    pub characters: usize,
}

/// The backtick run of a document opening line, `` (`{4,})markdown[ \t]* ``, in bytes.
pub(crate) fn opener(line: &str) -> Option<usize> {
    let run = line.len() - line.trim_start_matches('`').len();
    let rest = line[run..].strip_prefix("markdown")?;
    (run >= 4 && rest.trim_start_matches([' ', '\t']).is_empty()).then_some(run)
}

/// Whether `line` is exactly `prefix` followed by spaces and tabs.
fn is_fence(line: &str, prefix: &str) -> bool {
    line.strip_prefix(prefix)
        .is_some_and(|rest| rest.trim_start_matches([' ', '\t']).is_empty())
}

fn leading_backticks(line: &str) -> usize {
    let stripped = line.trim_start_matches(' ');
    stripped.len() - stripped.trim_start_matches('`').len()
}

/// A code fence line, as the module doc defines it: its backtick run and its info string,
/// trimmed.
fn code_fence(line: &str) -> Option<(usize, &str)> {
    let run = leading_backticks(line);
    let info = line.trim_start_matches(' ')[run..].trim_matches([' ', '\t']);
    (run >= 3 && !info.contains('`')).then_some((run, info))
}

/// The tag of a code fence: its info string's first word.
fn tag(info: &str) -> &str {
    info.split([' ', '\t']).next().unwrap_or_default()
}

/// Whether `line` closes a code fence opened with `run` backticks.
fn closes(line: &str, run: usize) -> bool {
    code_fence(line).is_some_and(|(found, info)| found >= run && info.is_empty())
}

/// The reply line of the first `msw-result` block: a fence tagged `yaml` whose next line starts
/// with `msw-result:`, anywhere, or a fence tagged `msw-result` outside `document`.
fn msw_result_fence(lines: &[&str], document: (usize, usize)) -> Option<usize> {
    (0..lines.len()).find(|&i| {
        code_fence(lines[i]).is_some_and(|(_, info)| match tag(info) {
            "yaml" => lines
                .get(i + 1)
                .is_some_and(|next| next.trim_start().starts_with("msw-result:")),
            "msw-result" => !(document.0..document.1).contains(&i),
            _ => false,
        })
    })
}

/// The document block as `(first, last, fence)`: the document is `lines[first..last]`, opened
/// with `fence` backticks. Code fences before the first document block are followed, so a
/// document opened inside one is refused as wrapped; text after it is ignored, except another
/// document block.
fn find_document(lines: &[&str]) -> Result<(usize, usize, usize), Fault> {
    let mut blocks = Vec::new();
    let mut open: Option<(usize, usize)> = None;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if let Some((run, at)) = open {
            if closes(line, run) {
                open = None;
            } else if blocks.is_empty() && opener(line).is_some() {
                return Err(Fault::new(
                    format!(
                        "line {}: the document block opens inside the code fence opened on line \
                         {}; reply with the document block alone",
                        i + 1,
                        at + 1
                    ),
                    "rule 7",
                ));
            }
            i += 1;
            continue;
        }
        if let Some(fence) = opener(line) {
            let closer = "`".repeat(fence);
            let Some(j) = (i + 1..lines.len()).find(|&j| is_fence(lines[j], &closer)) else {
                return Err(Fault::new(
                    format!(
                        "line {}: document block opened with {fence} backticks is never closed",
                        i + 1
                    ),
                    "rule 2",
                ));
            };
            blocks.push((i + 1, j, fence));
            i = j + 1;
            continue;
        }
        if let Some((run, _)) = code_fence(line) {
            open = Some((run, i));
        }
        i += 1;
    }
    match blocks.as_slice() {
        [] => Err(Fault::new(
            "no document block (a line of 4 or more backticks followed by 'markdown')",
            "rule 1",
        )),
        [only] => Ok(*only),
        _ => {
            let starts: Vec<String> = blocks
                .iter()
                .map(|(first, _, _)| first.to_string())
                .collect();
            Err(Fault::new(
                format!(
                    "{} document blocks, opened on lines {}; expected exactly one",
                    blocks.len(),
                    starts.join(", ")
                ),
                "rule 6",
            ))
        }
    }
}

/// Rules 3, 8 and 9 over the document `lines[first..last]`, opened with `fence` backticks.
fn check_fences(lines: &[&str], first: usize, last: usize, fence: usize) -> Result<(), Fault> {
    let mut open: Option<(usize, usize)> = None;
    for (at, line) in lines.iter().enumerate().take(last).skip(first) {
        let run = leading_backticks(line);
        if run >= fence {
            return Err(Fault::new(
                format!(
                    "line {}: a run of {run} backticks inside a document opened with {fence}; \
                     open it with more backticks",
                    at + 1
                ),
                "rule 3",
            ));
        }
        match open {
            Some((run, _)) if closes(line, run) => open = None,
            Some(_) => {}
            None => {
                let Some((run, info)) = code_fence(line) else {
                    continue;
                };
                let tag = tag(info);
                if tag == "msw-result" || ArtefactKind::ALL.iter().any(|k| k.as_str() == tag) {
                    return Err(Fault::new(
                        format!(
                            "line {}: a code fence tagged {tag:?} in the document; put its data \
                             in the frontmatter",
                            at + 1
                        ),
                        "rule 9",
                    ));
                }
                open = Some((run, at));
            }
        }
    }
    match open {
        Some((run, at)) => Err(Fault::new(
            format!(
                "line {}: the code fence opened with {run} backticks is never closed in the \
                 document",
                at + 1
            ),
            "rule 8",
        )),
        None => Ok(()),
    }
}

/// The fault of a frontmatter `read` refused, at reply line `first`, the document's first line.
fn frontmatter_fault(error: &ReadError, first: usize) -> Fault {
    let rule = match error {
        ReadError::NoBlock | ReadError::Unclosed => "rule 4",
        _ => "rule 5",
    };
    Fault::new(format!("line {first}: {error}"), rule)
}

/// The canonical form of a document: every run of CRs before an LF removed, the trailing CRs
/// and LFs dropped, and exactly one LF appended. A CR followed by anything other than an LF or
/// another CR, a byte order mark and trailing spaces stay. The form is a fixed point:
/// `canonical(&canonical(x)) == canonical(x)`. The UTF-8 bytes of this form are what is saved
/// and what an output's sha256 covers.
pub fn canonical(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 1);
    let mut crs = 0;
    for c in text.chars() {
        match c {
            '\r' => crs += 1,
            '\n' => {
                crs = 0;
                out.push('\n');
            }
            _ => {
                out.extend(std::iter::repeat_n('\r', crs));
                crs = 0;
                out.push(c);
            }
        }
    }
    out.truncate(out.trim_end_matches(['\r', '\n']).len());
    out.push('\n');
    out
}

/// The reply's document and outcome, at stage round `round`, saved at `path`.
fn extract(text: &str, round: u32, path: &str) -> Result<Capture, Fault> {
    let raw: Vec<&str> = text.split('\n').collect();
    let lines: Vec<&str> = raw
        .iter()
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    let found = find_document(&lines);
    let span = found
        .as_ref()
        .map_or((0, 0), |&(first, last, _)| (first, last));
    if let Some(at) = msw_result_fence(&lines, span) {
        return Err(Fault::new(
            format!(
                "line {}: an `msw-result` block; the stage result goes in the document's \
                 frontmatter",
                at + 1
            ),
            "rule 6",
        ));
    }
    let (first, last, fence) = found?;
    check_fences(&lines, first, last, fence)?;
    let document = canonical(&lines[first..last].join("\n"));
    let read = frontmatter::read(&document).map_err(|e| frontmatter_fault(&e, first + 1))?;
    let header = read.frontmatter.header();
    let found = check::stage_questions(header.status(), &header.questions);
    if !found.is_empty() {
        let listed: Vec<String> = found.iter().map(ToString::to_string).collect();
        return Err(Fault::violations(&listed, QUESTIONS, CONTENT_RULE));
    }
    let outcome = StageResult {
        round,
        outputs: vec![StageOutput {
            kind: header.artefact,
            path: path.to_owned(),
            sha256: digest(document.as_bytes()),
        }],
        ..header.clone()
    };
    Ok(Capture {
        characters: document.chars().count(),
        document,
        record: record(&outcome),
        outcome,
    })
}

/// The result record of `outcome`: its serde naming in declaration order, with `round` moved
/// after `artefact`, as `json.dumps(indent=2, ensure_ascii=False)` writes it, with a final
/// newline.
fn record(outcome: &StageResult) -> String {
    let text = serde_naming::to_text(outcome).expect("a read header writes in serde naming");
    let mut tree = json::read(&text).expect("serde naming writes strict JSON");
    if let Json::Object(entries) = &mut tree
        && let Some(at) = entries.iter().position(|(key, _)| key == "round")
    {
        let round = entries.remove(at);
        let after = entries
            .iter()
            .position(|(key, _)| key == "artefact")
            .map_or(0, |at| at + 1);
        entries.insert(after, round);
    }
    json::to_file_text(&tree, Style::DISK)
}

/// Reads a stored result record, `<name>.result.json`, as the [`StageResult`] it holds. A key
/// that names no field is ignored, so a record written by an older or a newer saver still reads.
///
/// # Errors
///
/// The text is not JSON, [`serde_naming::from_value`] refuses it, such as for an unknown status
/// or a value of the wrong type, or its `status` or `artefact` is absent or `null`, so the record
/// says nothing of the stage.
pub fn read_record(text: &str) -> Result<StageResult, String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|error| format!("not JSON: {error}"))?;
    let record: StageResult =
        serde_naming::from_value(&value, Read::Lenient).map_err(|error| error.to_string())?;
    if record.status == 0 {
        return Err("status: absent or null".to_owned());
    }
    if record.artefact == 0 {
        return Err("artefact: absent or null".to_owned());
    }
    Ok(record)
}

/// Captures the document of `reply` at stage round `round`, to be saved at `path`.
pub fn capture(reply: &str, round: u32, path: &str) -> Result<Capture, Fault> {
    if py_strip(reply).is_empty() {
        return Err(Fault::new("no reply text", "rule 1"));
    }
    extract(reply, round, path)
}

/// Checks a captured outcome against the stage that returned it: its `artefact` is `artefact`,
/// its outputs' paths are exactly `[.mintswarm/job/outputs/<artefact>.md]`, and a `failed`
/// outcome has a non-blank `reason`. Every mismatch is listed at once, each starting with its
/// field, under [`EXPECTED`], quoting [`EXPECTED_RULE`].
///
/// `questions` empty under `needs_input` is not checked here: [`capture`] has already rejected it
/// under the `needs_input` status rule, listed under [`QUESTIONS`] and quoting [`CONTENT_RULE`],
/// with the message `needs_input needs a must_decide or recommended question` that
/// [`check::stage_questions`] gives.
pub fn check_expected(outcome: &StageResult, artefact: ArtefactKind) -> Result<(), Fault> {
    let mut found = Vec::new();
    let kind = artefact_kind(outcome.artefact);
    if kind != Some(artefact) {
        found.push(format!(
            "artefact: {:?} is not the stage's artefact {:?}",
            kind.map_or("unspecified", ArtefactKind::as_str),
            artefact.as_str()
        ));
    }
    let expected = format!(".mintswarm/job/outputs/{}.md", artefact.as_str());
    let paths: Vec<&str> = outcome.outputs.iter().map(|o| o.path.as_str()).collect();
    if paths != [expected.as_str()] {
        found.push(format!(
            "outputs: [{}] must be exactly [{expected}]",
            paths.join(", ")
        ));
    }
    if outcome.status() == StageStatus::Failed && outcome.reason.trim().is_empty() {
        found.push("reason: a failed outcome needs a reason, in one sentence".into());
    }
    if found.is_empty() {
        Ok(())
    } else {
        Err(Fault::violations(&found, EXPECTED, EXPECTED_RULE))
    }
}
