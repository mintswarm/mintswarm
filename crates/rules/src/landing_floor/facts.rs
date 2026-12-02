//! The landing facts, checked as `read_facts` in `.mintswarm/dogfood/landing/floor.py` checks
//! them, from the strict JSON tree rather than as a typed `FactsRecord`: a verdict or conclusion
//! value the rules do not know is a hit, never unusable input.
//!
//! Every problem is a fixed string built from the check, the field path (such as
//! `review_rounds[2].current`) and the floor's own commits. It never quotes a value, a path or a
//! JSON fragment from the facts, nor the duplicate key or the constant a JSON error is about.

use mintswarm_domain::ids::RevId;
use mintswarm_domain::records::{Check, CheckSource, Json};

use crate::exit::Unusable;
use crate::json::{self, ReadErrorKind};

/// The facts' `tool`: `collect-facts.py`'s.
pub const TOOL: &str = "mintswarm-landing-facts";

/// The facts' `version`.
pub const VERSION: i64 = 3;

/// A kept review round as the rules read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Round {
    /// The round number, positive and above the previous round's.
    pub round: i128,
    /// The commit the round judged, a full hash.
    pub commit: String,
    /// The verdict as given, known or not.
    pub verdict: String,
}

/// A steer as the rules read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Steer {
    /// Where it was given.
    pub kind: String,
    /// Who gave it.
    pub author: String,
    /// When.
    pub time: String,
    /// Its URL.
    pub url: String,
}

/// What the rules read from the facts.
#[derive(Clone, Debug, PartialEq)]
pub struct Facts {
    /// The checks on the head, in file order, conclusions as given.
    pub checks: Vec<Check>,
    /// The kept review rounds, in increasing round order.
    pub review_rounds: Vec<Round>,
    /// The steers.
    pub steers: Vec<Steer>,
    /// The logins of the pending re-requested reviewers.
    pub review_requests: Vec<String>,
    /// `approval` as given, `None` when the key is absent.
    pub approval: Option<Json>,
}

/// A field's type, as `FACTS_LISTS` checks it.
#[derive(Clone, Copy)]
enum Kind {
    String,
    StringOrNull,
    Integer,
    Hash,
    Boolean,
    List,
}

impl Kind {
    fn holds(self, value: &Json) -> bool {
        match self {
            Kind::String => matches!(value, Json::String(_)),
            Kind::StringOrNull => matches!(value, Json::String(_) | Json::Null),
            Kind::Integer => matches!(value, Json::Int(_) | Json::UInt(_)),
            Kind::Hash => matches!(value, Json::String(s) if is_hash(s)),
            Kind::Boolean => matches!(value, Json::Bool(_)),
            Kind::List => matches!(value, Json::Array(_)),
        }
    }

    fn what(self) -> &'static str {
        match self {
            Kind::String => "a string",
            Kind::StringOrNull => "a string or null",
            Kind::Integer => "an integer",
            Kind::Hash => "a full commit hash",
            Kind::Boolean => "a boolean",
            Kind::List => "a list",
        }
    }
}

const CHECKS: &[(&str, Kind)] = &[
    ("name", Kind::String),
    ("conclusion", Kind::StringOrNull),
    ("source", Kind::String),
    ("app", Kind::StringOrNull),
];

const GATE_ROUNDS: &[(&str, Kind)] = &[
    ("round", Kind::Integer),
    ("commit", Kind::Hash),
    ("current", Kind::Boolean),
    ("verdict", Kind::String),
    ("failed_tests", Kind::List),
    ("reason", Kind::StringOrNull),
];

const REVIEW_ROUNDS: &[(&str, Kind)] = &[
    ("round", Kind::Integer),
    ("commit", Kind::Hash),
    ("current", Kind::Boolean),
    ("verdict", Kind::String),
];

const STEERS: &[(&str, Kind)] = &[
    ("kind", Kind::String),
    ("author", Kind::String),
    ("time", Kind::String),
    ("url", Kind::String),
];

/// The lists the facts must hold, in the order they are checked, with their entries' fields.
const LISTS: [(&str, &[(&str, Kind)]); 4] = [
    ("checks", CHECKS),
    ("gate_rounds", GATE_ROUNDS),
    ("review_rounds", REVIEW_ROUNDS),
    ("steers", STEERS),
];

/// A full commit hash: 40 or 64 lowercase hex digits.
pub fn is_hash(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn problem(text: impl AsRef<str>) -> Unusable {
    Unusable::new(format!("facts: {}", text.as_ref()))
}

/// The value at `key` of the object `entries`.
pub(crate) fn get<'j>(value: &'j Json, key: &str) -> Option<&'j Json> {
    match value {
        Json::Object(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
        _ => None,
    }
}

fn text(value: &Json) -> String {
    match value {
        Json::String(s) => s.clone(),
        _ => String::new(),
    }
}

fn optional_text(value: &Json) -> Option<String> {
    match value {
        Json::String(s) => Some(s.clone()),
        _ => None,
    }
}

fn integer(value: &Json) -> i128 {
    match value {
        Json::Int(i) => i128::from(*i),
        Json::UInt(u) => i128::from(*u),
        _ => 0,
    }
}

/// The class of a JSON error, never the key or the constant it is about.
fn class(kind: &ReadErrorKind) -> String {
    match kind {
        ReadErrorKind::Syntax => "not valid JSON".to_owned(),
        ReadErrorKind::DuplicateKey(_) => "a duplicate key".to_owned(),
        ReadErrorKind::Constant(_) => "a constant that is not JSON".to_owned(),
        ReadErrorKind::NonFinite => "a number that is not finite".to_owned(),
        ReadErrorKind::LoneSurrogate => "a lone surrogate escape".to_owned(),
        ReadErrorKind::IntegerOutOfRange => "an integer out of range".to_owned(),
        ReadErrorKind::TooDeep => format!("nesting deeper than {}", json::MAX_DEPTH),
    }
}

/// Checks one list's entries, as `read_facts` checks them, and returns them.
fn list<'j>(
    facts: &'j Json,
    key: &str,
    fields: &[(&str, Kind)],
    head: &str,
) -> Result<&'j [Json], Unusable> {
    let entries = match get(facts, key) {
        None => return Err(problem(format!("{key} is missing"))),
        Some(Json::Array(entries)) => entries,
        Some(_) => return Err(problem(format!("{key} must be a list"))),
    };
    let rounds = key.ends_with("_rounds");
    for (index, entry) in entries.iter().enumerate() {
        let at = format!("{key}[{index}]");
        if !matches!(entry, Json::Object(_)) {
            return Err(problem(format!("{at} must be an object")));
        }
        for (name, kind) in fields {
            match get(entry, name) {
                None => return Err(problem(format!("{at} has no {name}"))),
                Some(value) if !kind.holds(value) => {
                    return Err(problem(format!("{at}.{name} must be {}", kind.what())));
                }
                Some(_) => {}
            }
        }
        if rounds {
            let at_head = get(entry, "commit").map(text).as_deref() == Some(head);
            if get(entry, "current") != Some(&Json::Bool(at_head)) {
                let relation = if at_head { "is" } else { "is not" };
                return Err(problem(format!(
                    "{at}.current disagrees with its commit, which {relation} the head {head}"
                )));
            }
        }
        if key == "checks" && source(entry).is_none() {
            return Err(problem(format!(
                "{at}.source must be 'check-run' or 'status'"
            )));
        }
    }
    if rounds {
        let numbers: Vec<i128> = entries
            .iter()
            .map(|entry| get(entry, "round").map_or(0, integer))
            .collect();
        if numbers.iter().any(|n| *n < 1) || numbers.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(problem(format!(
                "{key} round numbers must be positive and strictly increasing"
            )));
        }
    }
    Ok(entries)
}

fn source(entry: &Json) -> Option<CheckSource> {
    match get(entry, "source") {
        Some(Json::String(s)) if s == "check-run" => Some(CheckSource::CheckRun),
        Some(Json::String(s)) if s == "status" => Some(CheckSource::Status),
        _ => None,
    }
}

fn field(entry: &Json, name: &str) -> String {
    get(entry, name).map(text).unwrap_or_default()
}

/// The facts `bytes`, checked against the floor's `base` and `head` commits in `read_facts`'
/// order: strict UTF-8 JSON holding an object; `tool` [`TOOL`]; `version` the integer
/// [`VERSION`]; `head`, then `base`, each a full hash equal to the floor's commit; then
/// `checks`, `gate_rounds`, `review_rounds` and `steers`, each a list whose entries are objects
/// with typed fields, each list finished before the next, a round's `current` agreeing with
/// whether its `commit` is the head, round numbers positive and strictly increasing, and a
/// check's `source` `check-run` or `status`; and last `review_requests`, a list of strings.
pub fn read(bytes: &[u8], base: &RevId, head: &RevId) -> Result<Facts, Unusable> {
    let text_bytes = std::str::from_utf8(bytes).map_err(|error| {
        problem(format!(
            "the file is not UTF-8 at byte {}",
            error.valid_up_to()
        ))
    })?;
    let facts = json::read(text_bytes).map_err(|error| {
        problem(format!(
            "the file is not strict JSON: {} at line {} column {}",
            class(&error.kind),
            error.line,
            error.column
        ))
    })?;
    if !matches!(facts, Json::Object(_)) {
        return Err(problem("the file is not a JSON object"));
    }
    if get(&facts, "tool") != Some(&Json::String(TOOL.to_owned())) {
        return Err(problem(format!("tool must be '{TOOL}'")));
    }
    if get(&facts, "version") != Some(&Json::Int(VERSION)) {
        return Err(problem(format!("version must be the integer {VERSION}")));
    }
    for (key, commit) in [("head", head), ("base", base)] {
        match get(&facts, key) {
            Some(Json::String(value)) if is_hash(value) => {
                if *value != commit.0 {
                    return Err(problem(format!(
                        "{key} is not the floor's {key} {}",
                        commit.0
                    )));
                }
            }
            _ => return Err(problem(format!("{key} must be a full commit hash"))),
        }
    }
    let mut lists = Vec::with_capacity(LISTS.len());
    for (key, fields) in LISTS {
        lists.push(list(&facts, key, fields, &head.0)?);
    }
    let requests = match get(&facts, "review_requests") {
        None => return Err(problem("review_requests is missing")),
        Some(Json::Array(requests)) => requests,
        Some(_) => return Err(problem("review_requests must be a list")),
    };
    if let Some(index) = requests
        .iter()
        .position(|login| !matches!(login, Json::String(_)))
    {
        return Err(problem(format!(
            "review_requests[{index}] must be a string"
        )));
    }

    let checks = lists[0]
        .iter()
        .map(|entry| Check {
            name: field(entry, "name"),
            conclusion: get(entry, "conclusion").and_then(optional_text),
            source: source(entry).unwrap_or(CheckSource::CheckRun),
            app: get(entry, "app").and_then(optional_text),
        })
        .collect();
    let review_rounds = lists[2]
        .iter()
        .map(|entry| Round {
            round: get(entry, "round").map_or(0, integer),
            commit: field(entry, "commit"),
            verdict: field(entry, "verdict"),
        })
        .collect();
    let steers = lists[3]
        .iter()
        .map(|entry| Steer {
            kind: field(entry, "kind"),
            author: field(entry, "author"),
            time: field(entry, "time"),
            url: field(entry, "url"),
        })
        .collect();
    Ok(Facts {
        checks,
        review_rounds,
        steers,
        review_requests: requests.iter().map(text).collect(),
        approval: get(&facts, "approval").cloned(),
    })
}
