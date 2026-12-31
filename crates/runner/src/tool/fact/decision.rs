//! `mintswarm-runner tool fact request` and `tool fact decision`: the writers of a decision's
//! request, its wait, the decision taken and the human wait span, which read the item and the
//! stage run from the fact journal and need no token.
//!
//! ```text
//! request --repo OWNER/NAME --issue N --kind K --stage S [--stage S2 ...] [--url U]
//!         [--time RFC3339] [--where github|session]
//! decision --repo OWNER/NAME --issue N --kind K --stage S [--stage S2 ...] [--url U]
//!          [--request-url R] --time RFC3339 --actor-kind A --actor LOGIN --verdict V
//!          [--where github|session]
//! ```
//!
//! `--kind` is a `mintswarm.decision.kind`, each `--stage` a `mintswarm.stage`, `--actor-kind` a
//! `mintswarm.actor.kind` and `--verdict` a `mintswarm.decision.verdict`, spelt as the catalogue
//! spells them. `--where` is `github` when absent, and then `--url` is required; with `session`
//! it is optional. Times are `YYYY-MM-DDTHH:MM:SSZ`, GitHub's form. The item is
//! `github.com/<owner>/<repo>#N`.
//!
//! **`request`** takes the item and the stage run from the item's latest `stage_run_started`
//! whose stage is one of the `--stage` values. Without one it takes the item from the item's
//! latest fact of any kind and attaches to the placeholder stage run whose `local` is
//! `["unrecorded-<first stage>"]`, adding the gap `run_unrecorded`. It writes a
//! `decision_requested` (`mintswarm.decision.required` true) at `--time`, the current time
//! without it, then a `wait_started` on the wait whose `local` is `["human", <request fact id>]`,
//! and prints both fact ids, one a line.
//!
//! **`decision`** takes the item's `decision_requested` of kind K whose URL is `--request-url`,
//! or without that flag the latest of kind K, with the run it concerns, its time and its fact id.
//! A `--time` before that time is refused, and nothing is written. It sets
//! `mintswarm.decision.confidence_fact` to the fact id of the item's latest `confidence_scored`
//! whose judge matches K (`plan_approval` the plan judge, `decomposition_approval` the
//! decomposition judge, `landing_approval` the landing judge), leaving it out without one. It
//! writes the `decision_taken` at `--time`, then the `wait` span of kind `human` from the request
//! time to `--time`, below the root, with the wait's `local` parts, and prints the fact id and
//! the span id, one a line. Without a matching request, it attaches to the latest started run of
//! the `--stage` values, else to the placeholder run, adds the gap `request_unrecorded` (and
//! `run_unrecorded` for the placeholder) and writes no wait span.
//!
//! Every fact is `live` from `tool`. "Latest" is the greatest fact time, the later journal line
//! winning a tie. Recording one decision twice derives the same ids, which deduplication on read
//! absorbs.
//!
//! **Exits.** 0 once every line is appended. 1, with one `fact <command>: ` line on stderr, when
//! the journal holds no fact for the item, so there is no item to write. 2, with that line, for
//! wrong arguments, a decision time before its request's, a journal that cannot be resolved, read
//! or written, and a fact that does not encode. A failed append may leave the lines before it,
//! which a rerun writes again with the same ids.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::time::SystemTime;

use mintswarm_domain::facts::catalogue::{
    ActorKind, DecisionKind, DecisionVerdict, DecisionWhere, ProvenanceSource, Stage,
};
use mintswarm_domain::facts::ids::ItemKey;
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_proto::otlp::Origin;
use mintswarm_rules::decision_facts::{self, DecisionError, DecisionInput, RequestInput};
use mintswarm_rules::exit::{Outcome, Unusable};

use super::item;
use super::{Flags, Stopped, item_facts, now_nanos, parse_value, write_all};
use crate::journal::JournalError;

pub use mintswarm_rules::decision_facts::{
    PLACEHOLDER_PREFIX, REQUEST_UNRECORDED, RUN_UNRECORDED, placeholder,
};

/// The usage line of `request`.
pub const REQUEST_USAGE: &str = "usage: mintswarm-runner tool fact request --repo OWNER/NAME \
     --issue N --kind K --stage S [--stage S ...] [--url U] [--time RFC3339] \
     [--where github|session]";

/// The usage line of `decision`.
pub const DECISION_USAGE: &str = "usage: mintswarm-runner tool fact decision --repo OWNER/NAME \
     --issue N --kind K --stage S [--stage S ...] [--url U] [--request-url R] --time RFC3339 \
     --actor-kind A --actor LOGIN --verdict V [--where github|session]";

/// Runs `tool fact request` on `argv`, the arguments after `request`.
pub fn request(
    argv: &[OsString],
    journal: &Result<PathBuf, JournalError>,
    origin: &Origin,
    clock: impl Fn() -> SystemTime,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let result = write_request(argv, journal, origin, &clock, stderr);
    super::finish("fact request", result, stdout, stderr)
}

/// Runs `tool fact decision` on `argv`, the arguments after `decision`.
pub fn decision(
    argv: &[OsString],
    journal: &Result<PathBuf, JournalError>,
    origin: &Origin,
    clock: impl Fn() -> SystemTime,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let result = write_decision(argv, journal, origin, &clock, stderr);
    super::finish("fact decision", result, stdout, stderr)
}

/// What both commands share: the item key, the kind, the stages, the URL and where.
struct Common {
    key: ItemKey,
    kind: DecisionKind,
    stages: Vec<Stage>,
    url: Option<String>,
    place: DecisionWhere,
}

fn common(flags: &Flags, usage: &str) -> Result<Common, Unusable> {
    let (owner, repo) = crate::tool::tracker::split_repo(flags.required("--repo"))
        .map_err(|e| Unusable::new(format!("{e}; {usage}")))?;
    let issue = super::issue_number(flags.required("--issue"))?;
    let key = item::key(owner, repo, issue).map_err(Unusable::new)?;
    let kind: DecisionKind = parse_value("--kind", flags.required("--kind"))?;
    let stages = flags
        .all("--stage")
        .iter()
        .map(|stage| parse_value::<Stage>("--stage", stage))
        .collect::<Result<Vec<_>, _>>()?;
    let place = match flags.get("--where") {
        None => DecisionWhere::Github,
        Some(text) => parse_value("--where", text)?,
    };
    let url = flags.get("--url").map(str::to_owned);
    if place == DecisionWhere::Github && url.is_none() {
        return Err(Unusable::new(format!(
            "--url is required with --where github; {usage}"
        )));
    }
    Ok(Common {
        key,
        kind,
        stages,
        url,
        place,
    })
}

/// A `--time` value in Unix nanoseconds.
fn time(text: &str) -> Result<u64, Unusable> {
    parse_utc_seconds(text)
        .map(|secs| secs.saturating_mul(1_000_000_000))
        .ok_or_else(|| Unusable::new(format!("--time must be YYYY-MM-DDTHH:MM:SSZ: {text:?}")))
}

/// The `Stopped` of a decision rule's refusal: no item is a hit, a time before the request's
/// a wrong argument.
fn stopped(error: DecisionError, key: &ItemKey) -> Stopped {
    match error {
        DecisionError::NoItem => Stopped::Hit(format!("the journal holds no fact for {key}")),
        DecisionError::BeforeRequest { request } => {
            Unusable::new(format!("--time is before the request's time, {request} ns")).into()
        }
    }
}

fn write_request(
    argv: &[OsString],
    journal: &Result<PathBuf, JournalError>,
    origin: &Origin,
    clock: &impl Fn() -> SystemTime,
    stderr: &mut impl Write,
) -> Result<Vec<String>, Stopped> {
    let flags = Flags::parse(
        argv,
        &["--repo", "--issue", "--kind", "--stage"],
        &["--url", "--time", "--where"],
        &["--stage"],
        REQUEST_USAGE,
    )?;
    let common = common(&flags, REQUEST_USAGE)?;
    let at = match flags.get("--time") {
        Some(text) => time(text)?,
        None => now_nanos(clock())?,
    };
    let dir = journal.as_ref().map_err(|e| Unusable::new(e.to_string()))?;
    let facts = item_facts(dir, &common.key, "fact request", stderr)?;
    let built = decision_facts::request(
        &facts,
        &RequestInput {
            kind: common.kind,
            stages: &common.stages,
            url: common.url,
            place: common.place,
            time: at,
            source: ProvenanceSource::Tool,
            item: None,
        },
    )
    .map_err(|error| stopped(error, &common.key))?;
    write_all(&built, dir, origin, clock)
}

fn write_decision(
    argv: &[OsString],
    journal: &Result<PathBuf, JournalError>,
    origin: &Origin,
    clock: &impl Fn() -> SystemTime,
    stderr: &mut impl Write,
) -> Result<Vec<String>, Stopped> {
    let flags = Flags::parse(
        argv,
        &[
            "--repo",
            "--issue",
            "--kind",
            "--stage",
            "--time",
            "--actor-kind",
            "--actor",
            "--verdict",
        ],
        &["--url", "--request-url", "--where"],
        &["--stage"],
        DECISION_USAGE,
    )?;
    let common = common(&flags, DECISION_USAGE)?;
    let at = time(flags.required("--time"))?;
    let actor_kind: ActorKind = parse_value("--actor-kind", flags.required("--actor-kind"))?;
    let verdict: DecisionVerdict = parse_value("--verdict", flags.required("--verdict"))?;
    let actor = flags.required("--actor").to_owned();
    let request_url = flags.get("--request-url");
    let dir = journal.as_ref().map_err(|e| Unusable::new(e.to_string()))?;
    let facts = item_facts(dir, &common.key, "fact decision", stderr)?;
    let built = decision_facts::decision(
        &facts,
        &DecisionInput {
            kind: common.kind,
            stages: &common.stages,
            url: common.url,
            place: common.place,
            request_url,
            time: at,
            actor_kind,
            actor,
            verdict,
            source: ProvenanceSource::Tool,
            item: None,
        },
    )
    .map_err(|error| stopped(error, &common.key))?;
    write_all(&built, dir, origin, clock)
}
