//! The kept rounds as the landing facts read them: the check of each round `keep-round` kept, and
//! the gate and review rounds the facts report.
//!
//! Every entry of the rounds directory not starting with `.` is a directory named `gates-<n>` or
//! `review-<n>`, each kind numbered 1 to k without gaps. Each round's `round.json` is
//! `keep-round`'s version 2 record of that kind and round, with its keys in order and `head` a
//! full commit hash, and lists exactly the files present apart from itself, sorted and each once,
//! each with a matching sha256. A gates round holds `gates.input.json`. A review round holds
//! exactly one of `review.md`, with the round's `address.md` when it was answered, and
//! `merge-triage.md`, the merge triage `keep-round --merge-triage` kept as the round, with no
//! address beside it; each document is read through its frontmatter.

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_domain::ctrf::{Verdict, kept_verdict};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::records::{
    FindingCounts, GateRound, Json, ReviewRound, ReviewVerdict, RoundFile, RoundRecord,
};
use mintswarm_domain::{MergeTriageVerdict, Severity};
use serde_json::Value;

use super::{Entry, as_str, entry_bytes, join, strict_json};
use crate::binding::digest;
use crate::exit::Unusable;
use crate::markdown::{py_strip, scan_fences};
use crate::py::{repr, repr_str};

/// The record of a kept round.
const ROUND_JSON: &str = "round.json";
/// `round.json`'s keys, in order.
const ROUND_KEYS: [&str; 7] = [
    "tool", "version", "kind", "round", "head", "kept_at", "files",
];
/// A gates round's input.
const GATES_INPUT: &str = "gates.input.json";
/// A gates round's report.
const GATES_REPORT: &str = "gates.ctrf.json";
/// The review document.
const REVIEW: &str = "review.md";
/// The answer to the review, kept beside it.
const ADDRESS: &str = "address.md";
/// The merge triage, kept as a review round in place of the review.
const MERGE_TRIAGE: &str = "merge-triage.md";

/// An entry of the rounds directory as the caller read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoundEntry {
    /// A directory, not a symbolic link, with its entries by name.
    Dir(BTreeMap<String, Entry>),
    /// Anything else: a symbolic link, a regular file or another kind.
    NotDir,
    /// A directory that could not be listed; why.
    Unlistable(String),
}

/// The kept rounds' directory as the caller read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptRounds {
    /// The directory, as given, for messages.
    pub dir: String,
    /// The directory's entries by name.
    pub entries: BTreeMap<String, RoundEntry>,
}

/// The two kinds of round.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Gates,
    Review,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Gates => "gates",
            Kind::Review => "review",
        }
    }

    /// The files a round of this kind may hold besides `round.json`.
    fn files(self) -> &'static [&'static str] {
        match self {
            Kind::Gates => &[GATES_REPORT, GATES_INPUT, "gates.md"],
            Kind::Review => &[ADDRESS, MERGE_TRIAGE, REVIEW],
        }
    }

    /// Why a round of this kind holding `names` lacks the document it must hold, or holds two
    /// that cannot go together; `None` when it holds what it must.
    fn problem(self, names: &[&str]) -> Option<String> {
        match self {
            Kind::Gates => (!names.contains(&GATES_INPUT)).then(|| format!("has no {GATES_INPUT}")),
            Kind::Review => match (names.contains(&REVIEW), names.contains(&MERGE_TRIAGE)) {
                (false, false) => Some(format!("has no {REVIEW} or {MERGE_TRIAGE}")),
                (true, true) => Some(format!("holds both {REVIEW} and {MERGE_TRIAGE}")),
                (false, true) if names.contains(&ADDRESS) => {
                    Some(format!("holds {ADDRESS} beside {MERGE_TRIAGE}"))
                }
                _ => None,
            },
        }
    }
}

/// A checked kept round.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Kept<'a> {
    /// The commit the round judged.
    head: String,
    /// `round.json`'s files.
    files: Vec<RoundFile>,
    /// Each listed file's bytes.
    data: BTreeMap<&'a str, &'a [u8]>,
}

/// The checked rounds of each kind, by round number.
pub(crate) struct Rounds<'a> {
    pub gates: BTreeMap<u32, Kept<'a>>,
    pub review: BTreeMap<u32, Kept<'a>>,
}

/// The kind and number an entry named `gates-<n>` or `review-<n>` gives, n matching
/// `[1-9][0-9]*` and fitting a round number.
fn round_name(entry: &str) -> Option<(Kind, u32)> {
    let (kind, number) = entry.split_once('-')?;
    let kind = match kind {
        "gates" => Kind::Gates,
        "review" => Kind::Review,
        _ => return None,
    };
    if !matches!(number.as_bytes().first(), Some(b'1'..=b'9'))
        || !number.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((kind, number.parse().ok()?))
}

/// Checks every kept round under `rounds`.
pub(crate) fn load(rounds: &KeptRounds) -> Result<Rounds<'_>, Unusable> {
    let mut found = Rounds {
        gates: BTreeMap::new(),
        review: BTreeMap::new(),
    };
    for (entry, content) in &rounds.entries {
        if entry.starts_with('.') {
            continue;
        }
        let path = join(&rounds.dir, entry);
        let named = round_name(entry).filter(|_| *content != RoundEntry::NotDir);
        let Some((kind, number)) = named else {
            return Err(Unusable::new(format!("{path} is not a kept round")));
        };
        let kept = load_round(&path, kind, number, content)?;
        match kind {
            Kind::Gates => found.gates.insert(number, kept),
            Kind::Review => found.review.insert(number, kept),
        };
    }
    for (kind, kept) in [(Kind::Gates, &found.gates), (Kind::Review, &found.review)] {
        let numbered = kept.keys().zip(1..).all(|(number, want)| *number == want);
        if !numbered {
            let shown: Vec<String> = kept.keys().map(u32::to_string).collect();
            return Err(Unusable::new(format!(
                "the kept {} rounds are not numbered 1 to k: [{}]",
                kind.name(),
                shown.join(", ")
            )));
        }
    }
    Ok(found)
}

/// Checks the round at `path` against its `round.json`.
fn load_round<'a>(
    path: &str,
    kind: Kind,
    number: u32,
    content: &'a RoundEntry,
) -> Result<Kept<'a>, Unusable> {
    let entries = match content {
        RoundEntry::Dir(entries) => entries,
        RoundEntry::Unlistable(why) => {
            return Err(Unusable::new(format!("cannot list {path}: {why}")));
        }
        RoundEntry::NotDir => return Err(Unusable::new(format!("{path} is not a kept round"))),
    };
    let record_path = join(path, ROUND_JSON);
    let record = strict_json(
        entry_bytes(entries.get(ROUND_JSON), &record_path)?,
        &record_path,
    )?;
    let fields = match &record {
        Json::Object(fields) if fields.iter().map(|(k, _)| k.as_str()).eq(ROUND_KEYS) => fields,
        _ => {
            let keys: Vec<String> = ROUND_KEYS.iter().map(|key| repr_str(key)).collect();
            return Err(Unusable::new(format!(
                "{record_path} does not have the keys [{}]",
                keys.join(", ")
            )));
        }
    };
    let field = |index: usize| &fields[index].1;
    let integer = |value: &Json, want: u32| matches!(value, Json::Int(i) if *i == i64::from(want));
    let identity = as_str(Some(field(0))) == Some(RoundRecord::TOOL)
        && integer(field(1), RoundRecord::VERSION)
        && as_str(Some(field(2))) == Some(kind.name())
        && integer(field(3), number);
    if !identity {
        return Err(Unusable::new(format!(
            "{record_path} is not keep-round's version {} record of {} round {number}",
            RoundRecord::VERSION,
            kind.name()
        )));
    }
    let head = match field(4) {
        Json::String(head) if full_hash(head) => head.clone(),
        other => {
            return Err(Unusable::new(format!(
                "{record_path}: head is not a full commit hash: {}",
                repr(other)
            )));
        }
    };
    let Json::Array(listed) = field(6) else {
        return Err(Unusable::new(format!("{record_path}: files is not a list")));
    };
    let mut files = Vec::new();
    for entry in listed {
        let file = match entry {
            Json::Object(pair)
                if pair.len() == 2 && pair[0].0 == "name" && pair[1].0 == "sha256" =>
            {
                match (&pair[0].1, &pair[1].1) {
                    (Json::String(name), Json::String(sha256))
                        if kind.files().contains(&name.as_str()) =>
                    {
                        Some(RoundFile {
                            name: name.clone(),
                            sha256: sha256.clone(),
                        })
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        let Some(file) = file else {
            return Err(Unusable::new(format!(
                "{record_path}: unexpected file entry {}",
                repr(entry)
            )));
        };
        files.push(file);
    }
    let names: Vec<&str> = files.iter().map(|file| file.name.as_str()).collect();
    if !names.windows(2).all(|pair| pair[0] < pair[1]) {
        return Err(Unusable::new(format!(
            "{record_path}: the files are repeated or not sorted"
        )));
    }
    if let Some(problem) = kind.problem(&names) {
        return Err(Unusable::new(format!("{path} {problem}")));
    }
    let present: BTreeSet<&str> = entries.keys().map(String::as_str).collect();
    let expected: BTreeSet<&str> = names.iter().copied().chain([ROUND_JSON]).collect();
    if present != expected {
        let shown = |items: &mut dyn Iterator<Item = &str>| {
            let items: Vec<String> = items.map(repr_str).collect();
            format!("[{}]", items.join(", "))
        };
        return Err(Unusable::new(format!(
            "{path} holds {}, round.json lists {}",
            shown(&mut present.iter().copied()),
            shown(&mut names.iter().copied())
        )));
    }
    let mut data = BTreeMap::new();
    for (name, file) in entries.iter().filter(|(name, _)| *name != ROUND_JSON) {
        let file_path = join(path, name);
        let bytes = entry_bytes(Some(file), &file_path)?;
        let listed = files.iter().find(|listed| listed.name == *name);
        if listed.is_none_or(|listed| listed.sha256 != digest(bytes)) {
            return Err(Unusable::new(format!(
                "{file_path} does not match its sha256 in round.json"
            )));
        }
        data.insert(name.as_str(), bytes);
    }
    Ok(Kept { head, files, data })
}

/// Whether `text` is 40 or 64 lowercase hex digits.
fn full_hash(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The facts' gate round `number` of a checked round, `head` being the facts' head.
pub(crate) fn gate_round(number: u32, kept: &Kept<'_>, head: &str) -> GateRound {
    let report = kept.data.get(GATES_REPORT).copied();
    let input = kept.data.get(GATES_INPUT).copied().unwrap_or_default();
    let verdict = kept_verdict(report, input);
    let reason = match &verdict {
        Verdict::Passed => None,
        Verdict::Failed { reason, .. } | Verdict::Unusable { reason } => Some(reason.clone()),
    };
    GateRound {
        round: number,
        commit: RevId(kept.head.clone()),
        current: kept.head == head,
        verdict: verdict.gate_verdict(),
        failed_tests: report.map(failed_tests).unwrap_or_default(),
        reason,
        files: kept.files.clone(),
    }
}

/// The names of a CTRF report's tests with status `failed` or `other`, a name that is not a string
/// as `None`; none when the report does not parse or is not CTRF.
fn failed_tests(report: &[u8]) -> Vec<Option<String>> {
    let Ok(report) = serde_json::from_slice::<Value>(report) else {
        return Vec::new();
    };
    if report.get("reportFormat").and_then(Value::as_str) != Some("CTRF") {
        return Vec::new();
    }
    let Some(tests) = report
        .get("results")
        .and_then(|results| results.get("tests"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    tests
        .iter()
        .filter(|test| {
            matches!(
                test.get("status").and_then(Value::as_str),
                Some("failed" | "other")
            )
        })
        .map(|test| test.get("name").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

/// The facts' review round `number` of a checked round, `dir` naming the round's directory and
/// `head` being the facts' head.
///
/// A round that holds `merge-triage.md` is read by [`triage_round`]. Otherwise the review
/// document is read through [`crate::frontmatter::read`] and must be a review: its
/// title is the first line after the frontmatter, its finding counts come from the frontmatter's
/// `findings`, and its verdict is the first non-blank line after the one `## Verdict` heading
/// outside code fences. A fenced list in the prose is not data and is not counted. A kept
/// `address.md` beside it must read as an address document.
pub(crate) fn review_round(
    number: u32,
    kept: &Kept<'_>,
    dir: &str,
    head: &str,
) -> Result<ReviewRound, Unusable> {
    if let Some(bytes) = kept.data.get(MERGE_TRIAGE).copied() {
        return triage_round(number, kept, bytes, &join(dir, MERGE_TRIAGE), head);
    }
    let place = &join(dir, REVIEW);
    let text = utf8(kept.data.get(REVIEW).copied().unwrap_or_default(), place)?;
    let document = crate::frontmatter::read(&text)
        .map_err(|error| Unusable::new(format!("{place}: {error}")))?;
    let Some(findings) = document.frontmatter.findings() else {
        return Err(Unusable::new(format!("{place} is not a review document")));
    };
    let title = format!("# Review round {number}:");
    if !document.body.starts_with(&title) {
        return Err(Unusable::new(format!("{place} is not titled '{title}'")));
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let fences = scan_fences(&lines);
    let headings: Vec<usize> = fences
        .outside
        .iter()
        .filter(|(_, line)| py_strip(line) == "## Verdict")
        .map(|(index, _)| *index)
        .collect();
    let [heading] = headings.as_slice() else {
        return Err(Unusable::new(format!(
            "{place} has {} '## Verdict' lines outside code fences, not one",
            headings.len()
        )));
    };
    let verdict = lines[heading + 1..]
        .iter()
        .map(|line| py_strip(line))
        .find(|line| !line.is_empty());
    let verdict = match verdict {
        Some("pass") => ReviewVerdict::Pass,
        Some("changes_required") => ReviewVerdict::ChangesRequired,
        other => {
            let shown = other.map_or_else(|| "None".to_owned(), repr_str);
            return Err(Unusable::new(format!(
                "{place}: the verdict {shown} is not pass or changes_required"
            )));
        }
    };
    if let Some(bytes) = kept.data.get(ADDRESS).copied() {
        let address = join(dir, ADDRESS);
        let document = crate::frontmatter::read(&utf8(bytes, &address)?)
            .map_err(|error| Unusable::new(format!("{address}: {error}")))?;
        if document.frontmatter.responses().is_none() {
            return Err(Unusable::new(format!(
                "{address} is not an address document"
            )));
        }
    }
    let count = |severity: Severity| {
        let found = findings
            .iter()
            .filter(|finding| finding.severity == severity)
            .count();
        u32::try_from(found).unwrap_or(u32::MAX)
    };
    Ok(ReviewRound {
        round: number,
        commit: RevId(kept.head.clone()),
        current: kept.head == head,
        verdict,
        findings: FindingCounts {
            blocker: count(Severity::Blocker),
            major: count(Severity::Major),
            minor: count(Severity::Minor),
            nit: count(Severity::Nit),
        },
        files: kept.files.clone(),
    })
}

/// The facts' review round `number` of a kept merge triage, `bytes` being its document at
/// `place` and `head` the facts' head.
///
/// The document is read through [`crate::frontmatter::read`] and must be a merge triage, its
/// title the first line after the frontmatter. Its verdict is `pass` for `clean` and
/// `changes_required` for `investigate`, and it counts no findings: its points are for the
/// review that follows.
fn triage_round(
    number: u32,
    kept: &Kept<'_>,
    bytes: &[u8],
    place: &str,
    head: &str,
) -> Result<ReviewRound, Unusable> {
    let text = utf8(bytes, place)?;
    let document = crate::frontmatter::read(&text)
        .map_err(|error| Unusable::new(format!("{place}: {error}")))?;
    let Some(triage) = document.frontmatter.merge_triage() else {
        return Err(Unusable::new(format!(
            "{place} is not a merge triage document"
        )));
    };
    let title = format!("# Merge triage round {number}:");
    if !document.body.starts_with(&title) {
        return Err(Unusable::new(format!("{place} is not titled '{title}'")));
    }
    let verdict = match triage.verdict {
        Some(MergeTriageVerdict::Clean) => ReviewVerdict::Pass,
        Some(MergeTriageVerdict::Investigate) => ReviewVerdict::ChangesRequired,
        None => {
            return Err(Unusable::new(format!("{place} has no verdict")));
        }
    };
    Ok(ReviewRound {
        round: number,
        commit: RevId(kept.head.clone()),
        current: kept.head == head,
        verdict,
        findings: FindingCounts {
            blocker: 0,
            major: 0,
            minor: 0,
            nit: 0,
        },
        files: kept.files.clone(),
    })
}

/// `bytes` as UTF-8 text with CRLF line ends made LF; `place` names the file in the refusal.
fn utf8(bytes: &[u8], place: &str) -> Result<String, Unusable> {
    std::str::from_utf8(bytes)
        .map(|text| text.replace("\r\n", "\n"))
        .map_err(|_| Unusable::new(format!("{place} is not UTF-8")))
}
