//! The kept rounds as the landing facts read them: the check of each round `keep-round` kept, and
//! the gate and review rounds the facts report.
//!
//! Every entry of the rounds directory not starting with `.` is a directory named `gates-<n>` or
//! `review-<n>`, each kind numbered 1 to k without gaps. Each round's `round.json` is
//! `keep-round`'s version 2 record of that kind and round, with its keys in order and `head` a
//! full commit hash, and lists exactly the files present apart from itself, sorted and each once,
//! each with a matching sha256. A gates round holds `gates.input.json` and a review round
//! `review.md`.

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_config::parse_yaml;
use mintswarm_domain::ctrf::{Verdict, kept_verdict};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::records::{
    FindingCounts, GateRound, Json, ReviewRound, ReviewVerdict, RoundFile, RoundRecord,
};
use serde_json::Value;

use super::{Entry, as_str, entry_bytes, join, strict_json};
use crate::binding::digest;
use crate::exit::Unusable;
use crate::markdown::{py_strip, scan_fences};
use crate::py::{lower, repr, repr_str};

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
/// The severities a finding may have, in the order the counts are written.
const SEVERITIES: [&str; 4] = ["blocker", "major", "minor", "nit"];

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
            Kind::Review => &["address.md", REVIEW],
        }
    }

    /// The file a round of this kind must hold.
    fn required(self) -> &'static str {
        match self {
            Kind::Gates => GATES_INPUT,
            Kind::Review => REVIEW,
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
    if !names.contains(&kind.required()) {
        return Err(Unusable::new(format!("{path} has no {}", kind.required())));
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

/// The facts' review round `number` of a checked round, `place` naming its review document and
/// `head` being the facts' head. The title is the first line after a leading frontmatter block,
/// or line 1 when there is none.
pub(crate) fn review_round(
    number: u32,
    kept: &Kept<'_>,
    place: &str,
    head: &str,
) -> Result<ReviewRound, Unusable> {
    let bytes = kept.data.get(REVIEW).copied().unwrap_or_default();
    let text = std::str::from_utf8(bytes)
        .map_err(|_| Unusable::new(format!("{place} is not UTF-8")))?
        .replace("\r\n", "\n");
    let lines: Vec<&str> = text.split('\n').collect();
    let title = format!("# Review round {number}:");
    let body = crate::frontmatter::split(&text).map_or(text.as_str(), |(_, body)| body);
    if !body.starts_with(&title) {
        return Err(Unusable::new(format!("{place} is not titled '{title}'")));
    }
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
    let found: Vec<&Vec<&str>> = fences
        .blocks
        .iter()
        .filter(|block| {
            lower(block.info) == "yaml"
                && block
                    .content
                    .first()
                    .is_some_and(|line| line.starts_with("findings:"))
        })
        .map(|block| &block.content)
        .collect();
    let [block] = found.as_slice() else {
        return Err(Unusable::new(format!(
            "{place} has {} yaml blocks starting with 'findings:', not one",
            found.len()
        )));
    };
    let parsed = parse_yaml(&(block.join("\n") + "\n")).map_err(|error| {
        Unusable::new(format!("{place}: cannot read the findings block: {error}"))
    })?;
    let none = Vec::new();
    let findings = match parsed.get("findings") {
        Some(Value::Null) => &none,
        Some(Value::Array(findings)) => findings,
        _ => return Err(Unusable::new(format!("{place}: findings is not a list"))),
    };
    let mut counts = [0u32; 4];
    for finding in findings {
        let severity = finding.get("severity");
        let index = severity
            .and_then(Value::as_str)
            .and_then(|name| SEVERITIES.iter().position(|known| *known == name));
        let Some(index) = index else {
            let shown = severity.map_or_else(
                || "None".to_owned(),
                |value| {
                    serde_json::from_value::<Json>(value.clone())
                        .map_or_else(|_| value.to_string(), |json| repr(&json))
                },
            );
            return Err(Unusable::new(format!(
                "{place}: a finding with severity {shown}"
            )));
        };
        counts[index] += 1;
    }
    let [blocker, major, minor, nit] = counts;
    Ok(ReviewRound {
        round: number,
        commit: RevId(kept.head.clone()),
        current: kept.head == head,
        verdict,
        findings: FindingCounts {
            blocker,
            major,
            minor,
            nit,
        },
        files: kept.files.clone(),
    })
}
