//! The landing facts: `landing/collect-facts.py assemble`'s rules over what its caller read, the
//! saved GitHub pages of a pull request, its kept rounds and the session's arguments, giving a
//! [`FactsRecord`].
//!
//! [`Args::parse`] checks the command line as the script's docstring has it: each option once, as
//! `--name value`, with N a positive integer, `--approved-at` a valid UTC time
//! `YYYY-MM-DDTHH:MM:SSZ`, `--approver` a GitHub login or an App's bot login, `--approval-url`
//! an https URL without whitespace, `--approval-id` a positive integer, and `--head` and `--base`
//! not starting with `-`. [`assemble`] then builds the record from [`Inputs`]:
//!
//! - the saved request and pull must name the arguments' PR, issue and head, and every listing
//!   has pages 1 to k, each but the last full and the last not, each read as strict JSON;
//! - the checks are the latest check run per app id and name, and the commit statuses, sorted by
//!   source, name, app and conclusion, leaving out the keeper's check runs whose names the
//!   required list does not hold, as merge guard 5 leaves them out;
//! - the kept rounds are checked and judged by [`rounds`]: gate rounds by
//!   [`mintswarm_domain::ctrf::kept_verdict`], review rounds by their verdict and the `findings`
//!   of their frontmatter, with a kept address document read through its frontmatter, and a
//!   merge triage kept as a review round by its `verdict`, `clean` as `pass` and `investigate` as
//!   `changes_required`, with no findings counted;
//! - the steers are the comments and reviews after the approval, or edited after it, by a person
//!   or by the keeper with the steer marker on a line of its own, sorted by time, kind and URL,
//!   each with its text, whether a trusted person gave it, and for an inline comment the place
//!   and for a review the state. A person is trusted by the rule of the tracking tracker
//!   ([`mintswarm_domain::corpus::is_trusted`]): listed in the config's trusted authors, or with a
//!   saved role that can write; a role that was not saved is none;
//! - the review requests are the requested reviewers who already gave an approving or
//!   changes-requested review;
//! - the approval binds the decision and kickoff-floor records and the assessment by sha256, the
//!   assessment with the confidence and band its frontmatter envelope gives.
//!
//! The keeper's login is the caller's to read: [`assemble`] takes it when it has it and returns
//! [`Refusal::NeedsKeeper`] at the first counted bot item with the marker when it has not, so the
//! caller reads the keeper's config only when it is needed and calls again with the login.
//!
//! Nothing here reads a file, runs a program or looks at the process: the caller supplies the
//! bytes and acts on the result.

pub mod rounds;

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_domain::corpus::{Evidence, is_trusted};
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::records::{
    Approval, AssessmentRef, BoundRecord, Check, CheckSource, DecisionRecord, FactsRecord,
    FloorRecord, Json, Steer, SteerKind, SteerVia,
};
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::{Login, RepoRole, skips_keeper_check};

use crate::binding::digest;
use crate::exit::Unusable;
use crate::json::{self, Style};
use crate::markdown::py_strip;
use crate::plan_decision::envelope::{self, envelope_problems};
use crate::py::{repr, repr_str};

pub use rounds::{KeptRounds, RoundEntry};

/// The usage line, appended to the argument refusals.
pub const USAGE: &str = "usage: mintswarm-runner tool landing-facts --worktree DIR assemble --responses DIR \
                         --pr N --issue N --head REF --base REF --approver LOGIN \
                         --approved-at TIME [--approval-url URL] [--approval-id ID] \
                         [--decision PATH] [--kickoff-floor PATH] [--assessment PATH] \
                         --rounds DIR";

/// The facts file, relative to the working directory.
pub const FACTS: &str = ".mintswarm/job/inputs/landing/facts.json";

/// The saved file of the authors' roles on the repository, by lower-case login, in the responses
/// directory.
pub const PERMISSIONS: &str = "permissions.json";

/// The steer marker the session puts on a line of its own.
pub const MARKER: &str = "<!-- mintswarm: steer -->";

/// The items of a full page.
const PER_PAGE: usize = 100;

/// The review states a re-request makes not current.
const REVIEWED: [&str; 2] = ["APPROVED", "CHANGES_REQUESTED"];

/// What an App's bot login ends in.
pub(crate) const BOT_SUFFIX: &str = "[bot]";

/// The options, each with whether it is required, in `collect-facts.py`'s order.
const OPTIONS: [(&str, bool); 13] = [
    ("--responses", true),
    ("--pr", true),
    ("--issue", true),
    ("--head", true),
    ("--base", true),
    ("--approver", true),
    ("--approved-at", true),
    ("--approval-url", false),
    ("--approval-id", false),
    ("--decision", false),
    ("--kickoff-floor", false),
    ("--assessment", false),
    ("--rounds", true),
];

/// The command line of `landing-facts assemble`, checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Args {
    /// The saved responses' directory, as given.
    pub responses: String,
    /// The pull request.
    pub pr: u64,
    /// The issue.
    pub issue: u64,
    /// The head, as given: revision syntax the caller resolves.
    pub head: String,
    /// The base, as given: revision syntax the caller resolves.
    pub base: String,
    /// The plan's approver.
    pub approver: String,
    /// When the plan was approved, as given.
    pub approved_at: String,
    /// The approval's URL.
    pub approval_url: Option<String>,
    /// The approval comment's id, in decimal digits.
    pub approval_id: Option<String>,
    /// The decision record's path.
    pub decision: Option<String>,
    /// The kickoff floor record's path.
    pub kickoff_floor: Option<String>,
    /// The assessment's path.
    pub assessment: Option<String>,
    /// Where the rounds are kept, as given.
    pub rounds: String,
    /// `approved_at` in seconds after the Unix epoch.
    approved_secs: u64,
}

impl Args {
    /// The arguments `argv`, those after `assemble`, give.
    ///
    /// # Errors
    ///
    /// [`Unusable`] on an unknown, repeated, valueless or missing option, or a value its rule
    /// refuses.
    pub fn parse(argv: &[String]) -> Result<Args, Unusable> {
        let mut values: BTreeMap<&str, &str> = BTreeMap::new();
        let mut rest = argv.iter();
        while let Some(name) = rest.next() {
            let Some(&(name, _)) = OPTIONS.iter().find(|(option, _)| option == name) else {
                return Err(Unusable::new(format!(
                    "unknown argument {}; {USAGE}",
                    repr_str(name)
                )));
            };
            if values.contains_key(name) {
                return Err(Unusable::new(format!("{name} is given twice")));
            }
            let Some(value) = rest.next() else {
                return Err(Unusable::new(format!("{name} needs a value")));
            };
            values.insert(name, value);
        }
        let missing: Vec<&str> = OPTIONS
            .iter()
            .filter(|(name, required)| *required && !values.contains_key(name))
            .map(|(name, _)| *name)
            .collect();
        if !missing.is_empty() {
            return Err(Unusable::new(format!(
                "missing {}; {USAGE}",
                missing.join(", ")
            )));
        }
        let required = |name: &str| values[name].to_owned();
        let optional = |name: &str| values.get(name).map(|value| (*value).to_owned());
        let pr = positive(values["--pr"], "--pr")?;
        let issue = positive(values["--issue"], "--issue")?;
        let approved_secs = parse_time(values["--approved-at"], "--approved-at")?;
        let approver = required("--approver");
        if !approver_login(&approver) {
            return Err(Unusable::new(format!(
                "--approver is not a GitHub login or an App's bot login: {}",
                repr_str(&approver)
            )));
        }
        let approval_url = optional("--approval-url");
        if let Some(url) = &approval_url
            && (!url.starts_with("https://") || url.chars().any(char::is_whitespace))
        {
            return Err(Unusable::new(format!(
                "--approval-url is not an https URL: {}",
                repr_str(url)
            )));
        }
        let approval_id = optional("--approval-id");
        if let Some(id) = &approval_id {
            positive(id, "--approval-id")?;
        }
        for name in ["--head", "--base"] {
            if values[name].starts_with('-') {
                return Err(Unusable::new(format!(
                    "{name} must not start with '-': {}",
                    repr_str(values[name])
                )));
            }
        }
        Ok(Args {
            responses: required("--responses"),
            pr,
            issue,
            head: required("--head"),
            base: required("--base"),
            approver,
            approved_at: required("--approved-at"),
            approval_url,
            approval_id,
            decision: optional("--decision"),
            kickoff_floor: optional("--kickoff-floor"),
            assessment: optional("--assessment"),
            rounds: required("--rounds"),
            approved_secs,
        })
    }
}

/// `value` as a positive integer, `[1-9][0-9]*`.
fn positive(value: &str, name: &str) -> Result<u64, Unusable> {
    let digits = value.as_bytes();
    let refused = || {
        Unusable::new(format!(
            "{name} must be a positive integer, got {}",
            repr_str(value)
        ))
    };
    if !matches!(digits.first(), Some(b'1'..=b'9')) || !digits.iter().all(u8::is_ascii_digit) {
        return Err(refused());
    }
    value.parse().map_err(|_| refused())
}

/// Whether `value` is an approver login as the facts record it: a GitHub login,
/// `[A-Za-z0-9-]+`, or an App's bot login, the same followed by [`BOT_SUFFIX`]. The landing
/// floor reads `approval.approver` by the same predicate.
pub(crate) fn approver_login(value: &str) -> bool {
    let name = value.strip_suffix(BOT_SUFFIX).unwrap_or(value);
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Whether `value` has the form `YYYY-MM-DDTHH:MM:SSZ`, digits where the form has them.
fn time_shaped(value: &str) -> bool {
    value.len() == 20
        && value.bytes().enumerate().all(|(index, byte)| match index {
            4 | 7 => byte == b'-',
            10 => byte == b'T',
            13 | 16 => byte == b':',
            19 => byte == b'Z',
            _ => byte.is_ascii_digit(),
        })
}

/// The seconds after the Unix epoch of the UTC time `value`, `place` naming it in a refusal.
fn parse_time(value: &str, place: &str) -> Result<u64, Unusable> {
    if !time_shaped(value) {
        return Err(Unusable::new(format!(
            "{place} is not a UTC time YYYY-MM-DDTHH:MM:SSZ: {}",
            repr_str(value)
        )));
    }
    parse_utc_seconds(value)
        .ok_or_else(|| Unusable::new(format!("{place} is not a valid time: {}", repr_str(value))))
}

/// [`parse_time`] of a JSON value, which must be a string.
fn parse_json_time(value: Option<&Json>, place: &str) -> Result<u64, Unusable> {
    match value {
        Some(Json::String(text)) => parse_time(text, place),
        other => Err(Unusable::new(format!(
            "{place} is not a UTC time YYYY-MM-DDTHH:MM:SSZ: {}",
            repr(other.unwrap_or(&Json::Null))
        ))),
    }
}

/// An entry of a directory as the caller read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// A regular file's bytes.
    Bytes(Vec<u8>),
    /// A symbolic link, which is never followed.
    Symlink,
    /// Something else: a directory, a device or a socket.
    Other,
    /// A regular file that could not be read; why.
    Unreadable(String),
}

/// `dir` joined with `name` for a message, as Python's `Path / name` shows it.
fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() || dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// The bytes of `entry`, at `path` for a refusal.
fn entry_bytes<'a>(entry: Option<&'a Entry>, path: &str) -> Result<&'a [u8], Unusable> {
    match entry {
        Some(Entry::Bytes(bytes)) => Ok(bytes),
        None => Err(Unusable::new(format!("{path} is missing"))),
        Some(Entry::Symlink) => Err(Unusable::new(format!("{path} is a symbolic link"))),
        Some(Entry::Other) => Err(Unusable::new(format!(
            "cannot read {path}: not a regular file"
        ))),
        Some(Entry::Unreadable(why)) => Err(Unusable::new(format!("cannot read {path}: {why}"))),
    }
}

/// `bytes` read as strict JSON, `place` naming them in a refusal.
fn strict_json(bytes: &[u8], place: &str) -> Result<Json, Unusable> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| Unusable::new(format!("{place} is not JSON: not UTF-8 text")))?;
    json::read(text).map_err(|error| Unusable::new(format!("{place} is not JSON: {error}")))
}

/// The value of `key` in `value` when it is an object.
fn get<'a>(value: &'a Json, key: &str) -> Option<&'a Json> {
    match value {
        Json::Object(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
        _ => None,
    }
}

/// The string `value` holds, if it is one.
fn as_str(value: Option<&Json>) -> Option<&str> {
    match value {
        Some(Json::String(text)) => Some(text),
        _ => None,
    }
}

/// `str(value)` in Python: a string as itself, anything else, a missing value as `None`, by its
/// `repr`.
fn py_str(value: Option<&Json>) -> String {
    match value {
        Some(Json::String(text)) => text.clone(),
        Some(other) => repr(other),
        None => "None".to_owned(),
    }
}

/// The saved GitHub pages, in `fetch`'s layout: `request.json` and `<name>.<K>.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Responses {
    /// The directory, as given, for messages.
    pub dir: String,
    /// The directory's entries by name.
    pub entries: BTreeMap<String, Entry>,
}

impl Responses {
    /// The page `name`, read as strict JSON.
    fn load(&self, name: &str) -> Result<Json, Unusable> {
        let path = join(&self.dir, name);
        strict_json(entry_bytes(self.entries.get(name), &path)?, &path)
    }

    /// The items of the listing `name`, every page's under `key`, or each page itself when `key`
    /// is `None`.
    fn listing(&self, name: &str, key: Option<&str>) -> Result<Vec<Json>, Unusable> {
        let mut pages: Vec<u64> = self
            .entries
            .keys()
            .filter_map(|entry| page_number(entry, name))
            .collect();
        pages.sort_unstable();
        let numbered = !pages.is_empty() && pages.iter().zip(1..).all(|(page, want)| *page == want);
        if !numbered {
            let shown: Vec<String> = pages.iter().map(u64::to_string).collect();
            return Err(Unusable::new(format!(
                "{}: the pages of {name} are not numbered 1 to k: [{}]",
                self.dir,
                shown.join(", ")
            )));
        }
        let mut items = Vec::new();
        let last = pages.len() as u64;
        for page in pages {
            let data = self.load(&format!("{name}.{page}.json"))?;
            let found =
                match key {
                    None => match data {
                        Json::Array(found) => Some(found),
                        _ => None,
                    },
                    Some(key) => match data {
                        Json::Object(entries) => entries
                            .into_iter()
                            .find(|(k, _)| k == key)
                            .and_then(|(_, value)| match value {
                                Json::Array(found) => Some(found),
                                _ => None,
                            }),
                        _ => None,
                    },
                };
            let Some(found) = found else {
                return Err(Unusable::new(format!(
                    "{name} page {page} is not of the expected shape"
                )));
            };
            if page != last && found.len() != PER_PAGE {
                return Err(Unusable::new(format!(
                    "{name} page {page} has {} items but is not the last",
                    found.len()
                )));
            }
            if page == last && found.len() >= PER_PAGE {
                return Err(Unusable::new(format!(
                    "{name} ends with a full page {page}: the listing is truncated"
                )));
            }
            items.extend(found);
        }
        Ok(items)
    }
}

/// K of an entry named `<name>.<K>.json`, K matching `[1-9][0-9]*`; a K too large to count is
/// the largest number, which no listing reaches.
fn page_number(entry: &str, name: &str) -> Option<u64> {
    let digits = entry
        .strip_prefix(name)?
        .strip_prefix('.')?
        .strip_suffix(".json")?;
    if !matches!(digits.as_bytes().first(), Some(b'1'..=b'9'))
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some(digits.parse().unwrap_or(u64::MAX))
}

/// Everything [`assemble`] reads, already read by the caller.
#[derive(Clone, Copy, Debug)]
pub struct Inputs<'a> {
    /// The checked command line.
    pub args: &'a Args,
    /// The full commit id `--head` resolved to.
    pub head: &'a str,
    /// The full commit id `--base` resolved to.
    pub base: &'a str,
    /// The saved pages.
    pub responses: &'a Responses,
    /// The kept rounds' directory, already checked to be outside the checkout.
    pub rounds: &'a KeptRounds,
    /// The bytes of `--decision`, when given.
    pub decision: Option<&'a [u8]>,
    /// The bytes of `--kickoff-floor`, when given.
    pub kickoff_floor: Option<&'a [u8]>,
    /// The bytes of `--assessment`, when given.
    pub assessment: Option<&'a [u8]>,
    /// The keeper's bot login, `<slug>[bot]`, once the caller has read it.
    pub keeper: Option<&'a str>,
    /// The keeper App slugs, from `tracker.actions.merge.apps`.
    pub keeper_apps: &'a [String],
    /// The check names the merge requires, from `tracker.actions.merge.required_checks`.
    pub required_checks: &'a [String],
    /// The logins whose steers are trusted whatever their role on the repository, from
    /// `tracker.ingest.trusted.authors`.
    pub trusted_authors: &'a [Login],
}

/// Why [`assemble`] gave no record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// An input cannot be used.
    Unusable(Unusable),
    /// A counted bot item carries the marker and [`Inputs::keeper`] is `None`: the caller reads
    /// the keeper's login and calls again.
    NeedsKeeper,
}

impl From<Unusable> for Refusal {
    fn from(unusable: Unusable) -> Self {
        Refusal::Unusable(unusable)
    }
}

/// The landing facts of `inputs`.
///
/// # Errors
///
/// [`Refusal::Unusable`] on any input that cannot be used, and [`Refusal::NeedsKeeper`] when the
/// keeper's login is needed and not given.
pub fn assemble(inputs: &Inputs<'_>) -> Result<FactsRecord, Refusal> {
    let args = inputs.args;
    let responses = inputs.responses;
    let fetched_at = check_request(responses, args.pr, args.issue, inputs.head)?;
    let checks = collect_checks(responses, inputs.keeper_apps, inputs.required_checks)?;
    let kept = rounds::load(inputs.rounds)?;
    let gate_rounds = kept
        .gates
        .iter()
        .map(|(number, round)| rounds::gate_round(*number, round, inputs.head))
        .collect();
    let review_rounds = kept
        .review
        .iter()
        .map(|(number, round)| {
            let dir = join(&inputs.rounds.dir, &format!("review-{number}"));
            rounds::review_round(*number, round, &dir, inputs.head)
        })
        .collect::<Result<Vec<_>, Unusable>>()?;
    let steers = collect_steers(responses, args, inputs.keeper, inputs.trusted_authors)?;
    let review_requests = collect_review_requests(responses)?;
    let approval = build_approval(inputs)?;
    Ok(FactsRecord {
        tool: FactsRecord::TOOL.to_owned(),
        version: FactsRecord::VERSION,
        pr: PrNumber(args.pr),
        issue: IssueNumber(args.issue),
        head: RevId(inputs.head.to_owned()),
        base: RevId(inputs.base.to_owned()),
        fetched_at,
        checks,
        gate_rounds,
        review_rounds,
        steers,
        review_requests,
        approval,
    })
}

/// Checks the saved request and pull against the arguments; the request's `fetched_at`.
fn check_request(
    responses: &Responses,
    pr: u64,
    issue: u64,
    head: &str,
) -> Result<String, Unusable> {
    let request = responses.load("request.json")?;
    if !matches!(request, Json::Object(_)) {
        return Err(Unusable::new("request.json is not an object"));
    }
    let numbers = [("pr", pr), ("issue", issue)];
    for (key, expected) in numbers {
        let got = get(&request, key);
        let equal = match got {
            Some(Json::Int(value)) => u64::try_from(*value) == Ok(expected),
            Some(Json::UInt(value)) => *value == expected,
            _ => false,
        };
        if !equal {
            return Err(Unusable::new(format!(
                "request.json has {key} {}, expected {expected}",
                py_str_repr(got)
            )));
        }
    }
    let got = get(&request, "head");
    if as_str(got) != Some(head) {
        return Err(Unusable::new(format!(
            "request.json has head {}, expected {}",
            py_str_repr(got),
            repr_str(head)
        )));
    }
    let pull = responses.load("pull.1.json")?;
    let number = get(&pull, "number");
    let same = match number {
        Some(Json::Int(value)) => u64::try_from(*value) == Ok(pr),
        Some(Json::UInt(value)) => *value == pr,
        _ => false,
    };
    if !same {
        return Err(Unusable::new(format!("the saved pull is not PR {pr}")));
    }
    let sha = get(&pull, "head").and_then(|value| get(value, "sha"));
    if as_str(sha) != Some(head) {
        return Err(Unusable::new(format!(
            "PR {pr}'s head is {}, not the head {head}",
            py_str_repr(sha)
        )));
    }
    let fetched_at = get(&request, "fetched_at");
    parse_json_time(fetched_at, "request.json's fetched_at")?;
    Ok(as_str(fetched_at).unwrap_or_default().to_owned())
}

/// `repr(value)`, a missing value as `None`.
fn py_str_repr(value: Option<&Json>) -> String {
    repr(value.unwrap_or(&Json::Null))
}

/// The checks on the head: the latest check run per app id and name, then the commit statuses,
/// sorted by source, name, app and conclusion. A check run by one of `keeper_apps` whose name
/// `required_checks` does not hold is left out, by [`skips_keeper_check`]; a commit status carries
/// no App and always stays.
fn collect_checks(
    responses: &Responses,
    keeper_apps: &[String],
    required_checks: &[String],
) -> Result<Vec<Check>, Unusable> {
    // insertion order is kept for runs that sort equal, as Python's dict keeps it
    let mut latest: Vec<((String, String), i128, Check)> = Vec::new();
    for run in responses.listing("check-runs", Some("check_runs"))? {
        let Some(name) = as_str(get(&run, "name")).map(str::to_owned) else {
            return Err(Unusable::new(format!(
                "a check run without a name: {}",
                repr(&run)
            )));
        };
        let ident = match get(&run, "id") {
            Some(Json::Int(value)) => i128::from(*value),
            Some(Json::UInt(value)) => i128::from(*value),
            _ => {
                return Err(Unusable::new(format!(
                    "check run {} has no integer id",
                    repr_str(&name)
                )));
            }
        };
        let completed = as_str(get(&run, "status")) == Some("completed");
        let conclusion = match get(&run, "conclusion") {
            _ if !completed => None,
            None | Some(Json::Null) => None,
            Some(Json::String(text)) => Some(text.clone()),
            Some(_) => {
                return Err(Unusable::new(format!(
                    "check run {} has a conclusion that is not a string",
                    repr_str(&name)
                )));
            }
        };
        let app = match get(&run, "app") {
            None | Some(Json::Null) => None,
            Some(app @ Json::Object(_)) => Some(app),
            Some(_) => {
                return Err(Unusable::new(format!(
                    "check run {} has an unreadable app",
                    repr_str(&name)
                )));
            }
        };
        // Python reads an empty app object as no app
        let app = app.filter(|app| !matches!(app, Json::Object(entries) if entries.is_empty()));
        let app_id = app.and_then(|app| get(app, "id"));
        let slug = match app.and_then(|app| get(app, "slug")) {
            None | Some(Json::Null) => None,
            Some(Json::String(text)) => Some(text.clone()),
            Some(_) => {
                return Err(Unusable::new(format!(
                    "check run {} has an app slug that is not a string",
                    repr_str(&name)
                )));
            }
        };
        let key = (py_str(app_id), name.clone());
        let check = Check {
            name,
            conclusion,
            source: CheckSource::CheckRun,
            app: slug,
        };
        match latest.iter_mut().find(|(k, _, _)| *k == key) {
            Some(entry) if ident > entry.1 => {
                entry.1 = ident;
                entry.2 = check;
            }
            Some(_) => {}
            None => latest.push((key, ident, check)),
        }
    }
    let mut checks: Vec<Check> = latest
        .into_iter()
        .map(|(_, _, check)| check)
        .filter(|check| {
            !skips_keeper_check(
                check.app.as_deref(),
                &check.name,
                keeper_apps,
                required_checks,
            )
        })
        .collect();
    for status in responses.listing("status", Some("statuses"))? {
        let (Some(context), Some(state)) = (
            as_str(get(&status, "context")),
            as_str(get(&status, "state")),
        ) else {
            return Err(Unusable::new(format!(
                "a commit status without a context or state: {}",
                repr(&status)
            )));
        };
        checks.push(Check {
            name: context.to_owned(),
            conclusion: Some(state.to_owned()),
            source: CheckSource::Status,
            app: None,
        });
    }
    let shown = |value: &Option<String>| value.clone().unwrap_or_else(|| "None".to_owned());
    checks.sort_by(|a, b| {
        let key = |c: &Check| {
            let source = match c.source {
                CheckSource::CheckRun => "check-run",
                CheckSource::Status => "status",
            };
            (source, c.name.clone(), shown(&c.app), shown(&c.conclusion))
        };
        key(a).cmp(&key(b))
    });
    Ok(checks)
}

/// The author of `item`, `(login, is_bot)`: a deleted user is `ghost`, not a bot.
fn author(item: &Json) -> Result<(String, bool), Unusable> {
    let user = match get(item, "user") {
        None | Some(Json::Null) => return Ok(("ghost".to_owned(), false)),
        Some(user) => user,
    };
    let Some(login) = as_str(get(user, "login")) else {
        return Err(Unusable::new(format!(
            "an item with an unreadable user: {}",
            py_str_repr(get(item, "html_url"))
        )));
    };
    let bot = as_str(get(user, "type")) == Some("Bot") || login.ends_with("[bot]");
    Ok((login.to_owned(), bot))
}

/// Whether some line of `body`, split at LF and stripped of whitespace, is the marker.
fn has_marker(body: Option<&Json>) -> Result<bool, Unusable> {
    match body {
        None | Some(Json::Null) => Ok(false),
        Some(Json::String(text)) => Ok(text.split('\n').any(|line| py_strip(line) == MARKER)),
        Some(_) => Err(Unusable::new("an item body is not a string")),
    }
}

/// The listings steers come from, with their kind.
const STEER_SOURCES: [(&str, SteerKind); 4] = [
    ("issue-comments", SteerKind::IssueComment),
    ("pr-comments", SteerKind::PrComment),
    ("reviews", SteerKind::Review),
    ("review-comments", SteerKind::ReviewComment),
];

/// The kind's name, as the records write it.
fn kind_name(kind: SteerKind) -> &'static str {
    match kind {
        SteerKind::IssueComment => "issue-comment",
        SteerKind::PrComment => "pr-comment",
        SteerKind::Review => "review",
        SteerKind::ReviewComment => "review-comment",
    }
}

/// The saved roles of the steers' authors, by lower-case login; none when the file is absent, as
/// in responses saved before they were read.
fn saved_roles(responses: &Responses) -> Result<BTreeMap<String, RepoRole>, Unusable> {
    if !responses.entries.contains_key(PERMISSIONS) {
        return Ok(BTreeMap::new());
    }
    let path = join(&responses.dir, PERMISSIONS);
    let bytes = entry_bytes(responses.entries.get(PERMISSIONS), &path)?;
    serde_json::from_slice(bytes)
        .map_err(|error| Unusable::new(format!("{path} holds no roles by login: {error}")))
}

/// The text of a steer, `null` and an absent body as the empty string.
fn body_text(body: Option<&Json>) -> Result<String, Unusable> {
    match body {
        None | Some(Json::Null) => Ok(String::new()),
        Some(Json::String(text)) => Ok(text.clone()),
        Some(_) => Err(Unusable::new("an item body is not a string")),
    }
}

/// The line an inline comment is on: `line`, or `original_line` when that is `null` or absent.
fn line_of(item: &Json) -> Option<u64> {
    let number = |key| match get(item, key) {
        Some(Json::Int(line)) => u64::try_from(*line).ok(),
        _ => None,
    };
    number("line").or_else(|| number("original_line"))
}

/// The steers given after the approval, sorted by time, kind and URL.
fn collect_steers(
    responses: &Responses,
    args: &Args,
    keeper: Option<&str>,
    authors: &[Login],
) -> Result<Vec<Steer>, Refusal> {
    let approved = args.approved_secs;
    let roles = saved_roles(responses)?;
    let trusted = |login: &str| {
        is_trusted(&Evidence::Tracking {
            login: &Login(login.to_owned()),
            trusted_authors: authors,
            permission: roles.get(&login.to_ascii_lowercase()).copied(),
        })
    };
    let mut steers = Vec::new();
    for (name, kind) in STEER_SOURCES {
        for item in responses.listing(name, None)? {
            if !matches!(item, Json::Object(_)) {
                return Err(Unusable::new(format!("an item of {name} is not an object")).into());
            }
            let Some(url) = as_str(get(&item, "html_url")) else {
                return Err(Unusable::new(format!("an item of {name} has no html_url")).into());
            };
            let mut edited_at = None;
            let stamp = if kind == SteerKind::Review {
                let submitted = get(&item, "submitted_at");
                if as_str(get(&item, "state")) == Some("PENDING")
                    || matches!(submitted, None | Some(Json::Null))
                {
                    continue;
                }
                submitted
            } else {
                let stamp = get(&item, "created_at");
                let updated = get(&item, "updated_at");
                if let Some(updated) = updated.filter(|value| **value != Json::Null)
                    && Some(updated) != stamp
                    && parse_json_time(Some(updated), &format!("the updated_at of {url}"))?
                        > approved
                {
                    edited_at = as_str(Some(updated)).map(str::to_owned);
                }
                stamp
            };
            let time = parse_json_time(stamp, &format!("the time of {url}"))?;
            if time <= approved && edited_at.is_none() {
                continue;
            }
            if args.approval_url.as_deref() == Some(url) {
                continue;
            }
            let comment = matches!(kind, SteerKind::IssueComment | SteerKind::PrComment);
            if let Some(id) = &args.approval_id
                && comment
                && py_str(get(&item, "id")) == *id
            {
                continue;
            }
            let (login, bot) = author(&item)?;
            let via = if !bot {
                SteerVia::Account
            } else if has_marker(get(&item, "body"))? {
                match keeper {
                    None => return Err(Refusal::NeedsKeeper),
                    Some(keeper) if login == keeper => SteerVia::Marker,
                    Some(_) => continue,
                }
            } else {
                continue;
            };
            let inline = |key| {
                as_str(get(&item, key))
                    .filter(|_| kind == SteerKind::ReviewComment)
                    .map(str::to_owned)
            };
            steers.push(Steer {
                kind,
                body: Some(body_text(get(&item, "body"))?),
                trusted: via == SteerVia::Marker || trusted(&login),
                path: inline("path"),
                line: line_of(&item).filter(|_| kind == SteerKind::ReviewComment),
                diff_hunk: inline("diff_hunk"),
                state: as_str(get(&item, "state"))
                    .filter(|_| kind == SteerKind::Review)
                    .map(str::to_owned),
                author: login,
                time: as_str(stamp).unwrap_or_default().to_owned(),
                edited_at,
                url: url.to_owned(),
                via,
            });
        }
    }
    steers.sort_by(|a, b| {
        (a.time.as_str(), kind_name(a.kind), a.url.as_str()).cmp(&(
            b.time.as_str(),
            kind_name(b.kind),
            b.url.as_str(),
        ))
    });
    Ok(steers)
}

/// The requested reviewers who already gave an approving or changes-requested review, sorted.
fn collect_review_requests(responses: &Responses) -> Result<Vec<String>, Unusable> {
    let pull = responses.load("pull.1.json")?;
    let requested = get(&pull, "requested_reviewers");
    let Some(Json::Array(requested)) = requested else {
        return Err(Unusable::new(format!(
            "the saved pull's requested_reviewers is not a list: {}",
            py_str_repr(requested)
        )));
    };
    let mut found = BTreeSet::new();
    for reviewer in requested {
        let Some(login) = as_str(get(reviewer, "login")) else {
            return Err(Unusable::new(format!(
                "a requested reviewer without a login: {}",
                repr(reviewer)
            )));
        };
        found.insert(login.to_owned());
    }
    let mut reviewed = BTreeSet::new();
    for review in responses.listing("reviews", None)? {
        if !matches!(review, Json::Object(_)) {
            return Err(Unusable::new("an item of reviews is not an object"));
        }
        if as_str(get(&review, "state")).is_some_and(|state| REVIEWED.contains(&state)) {
            reviewed.insert(author(&review)?.0);
        }
    }
    Ok(found.intersection(&reviewed).cloned().collect())
}

/// The approval, with its decision, kickoff floor and assessment when given.
fn build_approval(inputs: &Inputs<'_>) -> Result<Approval, Unusable> {
    let args = inputs.args;
    let bound = |path: &Option<String>,
                 bytes: Option<&[u8]>,
                 tool: &str,
                 script: &str|
     -> Result<Option<BoundRecord>, Unusable> {
        let (Some(path), Some(bytes)) = (path, bytes) else {
            return Ok(None);
        };
        let record = strict_json(bytes, path)?;
        if as_str(get(&record, "tool")) != Some(tool) {
            return Err(Unusable::new(format!(
                "{path} is not a {script} record (tool {tool})"
            )));
        }
        Ok(Some(BoundRecord {
            path: path.clone(),
            sha256: digest(bytes),
            record,
        }))
    };
    let decision = bound(
        &args.decision,
        inputs.decision,
        DecisionRecord::TOOL,
        "decision.py",
    )?;
    let kickoff_floor = bound(
        &args.kickoff_floor,
        inputs.kickoff_floor,
        FloorRecord::TOOL,
        "floor.py",
    )?;
    let assessment = match (&args.assessment, inputs.assessment) {
        (Some(path), Some(bytes)) => {
            let read = std::str::from_utf8(bytes)
                .ok()
                .and_then(|text| envelope_problems(text, &envelope::PLAN).ok());
            Some(AssessmentRef {
                path: path.clone(),
                sha256: digest(bytes),
                confidence: read.as_ref().map(|e| e.confidence),
                band: read.as_ref().map(|e| e.band),
            })
        }
        _ => None,
    };
    Ok(Approval {
        approver: args.approver.clone(),
        approved_at: args.approved_at.clone(),
        approval_ref: args
            .approval_url
            .clone()
            .or_else(|| args.approval_id.clone()),
        decision,
        kickoff_floor,
        assessment,
    })
}

/// The facts file's text: indent 2, non-ASCII as it is, keys in the record's order, and a final
/// newline.
///
/// # Errors
///
/// [`Unusable`] when the record cannot be turned into JSON, which a record [`assemble`] built
/// never is.
pub fn facts_text(record: &FactsRecord) -> Result<String, Unusable> {
    let value = json::to_json(record)
        .map_err(|error| Unusable::new(format!("cannot write the facts: {error}")))?;
    Ok(json::to_file_text(&value, Style::DISK))
}

/// The line printed once the facts are written to `path`.
pub fn summary(record: &FactsRecord, path: &str) -> String {
    format!(
        "facts: {} checks, {} gate rounds, {} review rounds, {} steers, {} pending review \
         requests in {path}",
        record.checks.len(),
        record.gate_rounds.len(),
        record.review_rounds.len(),
        record.steers.len(),
        record.review_requests.len()
    )
}
