//! A stage's output document and `msw-result` block, captured from its final reply.
//!
//! [`capture`] ports `.mintswarm/dogfood/save-output.py --text` without its I/O: it applies rules
//! 1–6 of "Returning the output" in `.mintswarm/stages.md`, reads the result block in the strict
//! subset of YAML that "Result block" and "Questions" describe, and runs the question checks. It
//! gives either the document exactly as `save-output.py` saves it, in the [`canonical`] form, with
//! the result record it writes beside it, or a [`Fault`] naming the rule `save-output.py` reports
//! broken, quoted from `stages.md`. The fault's own wording is this module's: it never reproduces
//! Python's `repr` or its JSON decoder's messages. [`capture_transcript`] first selects the reply
//! from a Claude Code transcript, as `save-output.py` does without `--text`.
//!
//! Lines are split at LF only, and a trailing CR is ignored when matching. The saved document is in
//! the [`canonical`] form, which drops every CR that ends a line. The record holds the stage round
//! the caller gives, and the document's kind, path and the sha256 of its canonical bytes. Rule
//! texts are quoted verbatim from `.mintswarm/stages.md`.
//!
//! [`check_expected`] adds what `save-output.py` cannot check, because it does not know the
//! stage: the `artefact`, the `outputs` and a `failed` outcome's `reason`. The runner calls it
//! after [`capture`].
//!
//! [`harvest`] reads the same transcripts for the run harvest: each message's model, times and
//! usage, the tool uses and the declared phases, from which [`crate::run_facts`] builds a stage
//! run's spans.
//!
//! Writing the files, the exit codes and the command line belong to the caller.

mod block;
pub mod harvest;
mod pyjson;
mod transcript;

use mintswarm_domain::ArtefactKind;
use mintswarm_domain::work::{OutcomeStatus, StageOutcome, StageOutput};

use crate::binding::digest;
use crate::json::{self, Style};
use crate::markdown::py_strip;

pub use transcript::{Selected, TranscriptCapture, capture_transcript};

/// The file every rule is quoted from.
pub const STAGES: &str = ".mintswarm/stages.md";

/// Rules 1–6 of "Returning the output" and the start of "Result block" in
/// `.mintswarm/stages.md`, verbatim, by the name a [`Fault`] gives them.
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
        "The runner saves the lines strictly between the opening and closing lines in the \
         canonical form: UTF-8, LF line endings and exactly one final newline. The first of them \
         is the document's `# ` title.",
    ),
    (
        "rule 5",
        "The reply contains exactly one such block before the result block. Lines inside it are \
         part of the document, never the start of another block.",
    ),
    (
        "rule 6",
        "After the closing line come only blank lines, then exactly one result block (below). \
         Text after the result block is ignored. A few lines of text may come before the \
         document block.",
    ),
    (
        "Result block",
        "End your final reply with exactly one block of this form; anything after it is \
         ignored:\n\n```yaml\nmsw-result:",
    ),
];

/// The last sentence of "Questions" in `.mintswarm/stages.md`, verbatim: the rule quoted when the
/// result block's content breaks the subset or the checks.
pub const CONTENT_RULE: &str = "The result block's keys and values follow the subset above, and \
                                its questions pass every check in this section; save-output.py \
                                lists every violation at once and saves nothing until all are \
                                fixed.";

/// The result-block template of "Result block" in `.mintswarm/stages.md`, verbatim, with its five
/// required keys: the rule [`check_expected`] quotes.
pub const EXPECTED_RULE: &str = "End your final reply with exactly one block of this form; \
anything after it is ignored:

```yaml
msw-result:
  status: complete          # complete | needs_input | failed
  artefact: analysis        # the kind of the document you return, one value of the closed ArtefactKind set: analysis | design | plan | decomposition | assessment | handoff | address | gates | review | landing | decision
  outputs: [.mintswarm/job/outputs/analysis.md]   # where the runner saves it
  questions: []             # the open questions and assumptions as a JSON array of question objects (see Questions); `[]` when none
  reason: \"\"                # failed: why, in one sentence";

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
    /// `rule 1` to `rule 6`, or `Result block`.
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

    /// A list of violations under `Result block`, quoting `quote`.
    fn violations(violations: &[String], quote: &'static str) -> Fault {
        let count = violations.len();
        let plural = if count > 1 { "s" } else { "" };
        let listed: Vec<String> = violations.iter().map(|v| format!("- {v}")).collect();
        Fault {
            fault: format!(
                "the result block has {count} violation{plural}:\n{}",
                listed.join("\n")
            ),
            rule: "Result block",
            quote,
        }
    }

    /// The fault and the rule it breaks, in the layout `save-output.py` prints after
    /// `save-output: `.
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

/// A reply that follows the rules: what `save-output.py` saves and prints for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capture {
    /// The document: the lines strictly between the fences, in the [`canonical`] form.
    pub document: String,
    /// The result block from `msw-result:` on, without its fences.
    pub result: String,
    /// The result block, read, with the stage round and the document's kind, path and sha256.
    pub outcome: StageOutcome,
    /// The result record: the outcome as `json.dumps(indent=2, ensure_ascii=False)` writes it,
    /// with a final newline.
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

/// `RESULT_FENCE`, ``` ```(?!`)(.*) ```: the text after a fence of exactly three backticks.
fn result_fence(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("```")?;
    (!rest.starts_with('`')).then_some(rest)
}

fn leading_backticks(line: &str) -> usize {
    let stripped = line.trim_start_matches(' ');
    stripped.len() - stripped.trim_start_matches('`').len()
}

/// Whether `lines[after..]` hold only blank lines, then a three-backtick fence line.
fn result_follows(lines: &[&str], after: usize) -> bool {
    let mut i = after;
    while i < lines.len() && py_strip(lines[i]).is_empty() {
        i += 1;
    }
    i < lines.len() && result_fence(lines[i]).is_some()
}

/// The document block as `(first, last, fence)`: the document is `lines[first..last]`, opened
/// with `fence` backticks.
fn find_document(lines: &[&str]) -> Result<(usize, usize, usize), Fault> {
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some(fence) = opener(lines[i]) else {
            i += 1;
            continue;
        };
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
        if result_follows(lines, j + 1) {
            break;
        }
        i = j + 1;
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
                "rule 5",
            ))
        }
    }
}

fn check_document(lines: &[&str], first: usize, last: usize, fence: usize) -> Result<(), Fault> {
    let body = &lines[first..last];
    if !body.first().is_some_and(|line| line.starts_with("# ")) {
        return Err(Fault::new(
            format!(
                "line {}: the document does not start with a '# ' title",
                first + 1
            ),
            "rule 4",
        ));
    }
    for (k, line) in body.iter().enumerate() {
        let run = leading_backticks(line);
        if run >= fence {
            return Err(Fault::new(
                format!(
                    "line {}: a run of {run} backticks inside a document opened with {fence}; \
                     open it with more backticks",
                    first + k + 1
                ),
                "rule 3",
            ));
        }
    }
    Ok(())
}

/// The result block's lines from `msw-result:` on, and the reply line of `msw-result:`.
fn find_result<'l>(lines: &[&'l str], after: usize) -> Result<(Vec<&'l str>, usize), Fault> {
    let mut i = after;
    while i < lines.len() && py_strip(lines[i]).is_empty() {
        i += 1;
    }
    if i == lines.len() {
        return Err(Fault::new(
            "no msw-result block after the document block",
            "rule 6",
        ));
    }
    let Some(tag) = result_fence(lines[i]) else {
        return Err(Fault::new(
            format!(
                "line {}: text between the document block and the result block: {:?}",
                i + 1,
                py_strip(lines[i])
            ),
            "rule 6",
        ));
    };
    if !is_fence(lines[i], "```yaml") {
        let tag = py_strip(tag);
        let found = if tag.is_empty() {
            "untagged".to_string()
        } else {
            format!("tagged {tag:?}")
        };
        return Err(Fault::new(
            format!(
                "line {}: the result block's fence is {found}; it must be ```yaml",
                i + 1
            ),
            "Result block",
        ));
    }
    if !lines
        .get(i + 1)
        .is_some_and(|line| line.starts_with("msw-result:"))
    {
        let found = lines
            .get(i + 1)
            .map_or_else(|| "nothing".to_string(), |line| format!("{line:?}"));
        return Err(Fault::new(
            format!(
                "line {}: the result block's first line is {found}; it must be 'msw-result:'",
                i + 2
            ),
            "Result block",
        ));
    }
    let Some(j) = (i + 2..lines.len()).find(|&j| is_fence(lines[j], "```")) else {
        return Err(Fault::new(
            format!("line {}: result block is never closed", i + 1),
            "Result block",
        ));
    };
    Ok((lines[i + 1..j].to_vec(), i + 2))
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

/// `save-output.py`'s `extract`: the reply's document, result block and outcome, at stage round
/// `round`.
fn extract(text: &str, round: u32) -> Result<Capture, Fault> {
    let raw: Vec<&str> = text.split('\n').collect();
    let lines: Vec<&str> = raw
        .iter()
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    let (first, last, fence) = find_document(&lines)?;
    check_document(&lines, first, last, fence)?;
    let (block, at) = find_result(&lines, last + 1)?;
    let read =
        block::parse_result(&block, at).map_err(|found| Fault::violations(&found, CONTENT_RULE))?;
    let document = canonical(&lines[first..last].join("\n"));
    let output = StageOutput {
        kind: read.artefact,
        path: read.outputs.into_iter().next().unwrap_or_default(),
        sha256: digest(document.as_bytes()),
    };
    let outcome = StageOutcome {
        status: read.status,
        artefact: read.artefact,
        round,
        outputs: vec![output],
        questions: read.questions,
        reason: read.reason,
        commit: read.commit,
        pr_title: read.pr_title,
    };
    let tree = json::to_json(&outcome).expect("a StageOutcome serialises to strict JSON");
    Ok(Capture {
        characters: document.chars().count(),
        document,
        result: block.join("\n"),
        record: json::to_file_text(&tree, Style::DISK),
        outcome,
    })
}

/// Captures the document and result block of `reply` at stage round `round`, as
/// `save-output.py --text --round <round>` reads it.
pub fn capture(reply: &str, round: u32) -> Result<Capture, Fault> {
    if py_strip(reply).is_empty() {
        return Err(Fault::new("no reply text", "rule 1"));
    }
    extract(reply, round)
}

/// Checks a captured outcome against the stage that returned it: its `artefact` is `artefact`,
/// its outputs' paths are exactly `[.mintswarm/job/outputs/<artefact>.md]`, and a `failed`
/// outcome has a non-blank `reason`. Every mismatch is listed at once, each starting with its
/// field, under `Result block`, quoting [`EXPECTED_RULE`].
///
/// `questions` empty under `needs_input` is not checked here: [`capture`] has already rejected it
/// under the `needs_input` status rule, quoting [`CONTENT_RULE`], with the message
/// `needs_input needs a must_decide or recommended question` that the domain's
/// `StageOutcome::check` gives. That message names the field through the status rule rather than
/// starting with `questions:`.
pub fn check_expected(outcome: &StageOutcome, artefact: ArtefactKind) -> Result<(), Fault> {
    let mut found = Vec::new();
    if outcome.artefact != artefact {
        found.push(format!(
            "artefact: {:?} is not the stage's artefact {:?}",
            outcome.artefact.as_str(),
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
    if outcome.status == OutcomeStatus::Failed && outcome.reason.trim().is_empty() {
        found.push("reason: a failed outcome needs a reason, in one sentence".into());
    }
    if found.is_empty() {
        Ok(())
    } else {
        Err(Fault::violations(&found, EXPECTED_RULE))
    }
}
