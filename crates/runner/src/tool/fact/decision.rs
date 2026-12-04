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
    self, Actor, ActorKind, Decision, DecisionKind, DecisionVerdict, DecisionWhere, Judge,
    Provenance, ProvenanceKind, ProvenanceSource, Stage, WaitKind,
};
use mintswarm_domain::facts::ids::{ItemKey, SpanKind};
use mintswarm_domain::facts::{Fact, Item, LogFact, SpanConcerns, SpanFact, SpanRef, kinds};
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_proto::otlp::Origin;
use mintswarm_rules::exit::{Outcome, Unusable};

use super::item;
use super::{Flags, Stopped, item_facts, now_nanos, parse_value, write_all};
use crate::journal::JournalError;

/// The usage line of `request`.
pub const REQUEST_USAGE: &str = "usage: mintswarm-runner tool fact request --repo OWNER/NAME \
     --issue N --kind K --stage S [--stage S ...] [--url U] [--time RFC3339] \
     [--where github|session]";

/// The usage line of `decision`.
pub const DECISION_USAGE: &str = "usage: mintswarm-runner tool fact decision --repo OWNER/NAME \
     --issue N --kind K --stage S [--stage S ...] [--url U] [--request-url R] --time RFC3339 \
     --actor-kind A --actor LOGIN --verdict V [--where github|session]";

/// The gap of a fact whose stage run was not recorded.
pub const RUN_UNRECORDED: &str = "run_unrecorded";

/// The gap of a decision whose request was not recorded.
pub const REQUEST_UNRECORDED: &str = "request_unrecorded";

/// The prefix of a placeholder run's `local` part.
pub const PLACEHOLDER_PREFIX: &str = "unrecorded-";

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

fn provenance(gaps: Vec<String>) -> Provenance {
    Provenance {
        kind: ProvenanceKind::Live,
        source: ProvenanceSource::Tool,
        gaps: (!gaps.is_empty()).then_some(gaps),
    }
}

/// The span of the placeholder run of `stage`.
pub fn placeholder(stage: Stage) -> SpanRef {
    let name = serde_json::to_value(stage)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default();
    SpanRef {
        span: SpanKind::StageRun,
        local: vec![format!("{PLACEHOLDER_PREFIX}{name}")],
    }
}

/// The time of a log fact, `None` for spans.
fn log_time(fact: &Fact) -> Option<u64> {
    Some(match fact {
        Fact::StageRunStarted(log) => log.time,
        Fact::DecisionRequested(log) => log.time,
        Fact::ConfidenceScored(log) => log.time,
        _ => return None,
    })
}

/// The latest of `facts` that `pick` takes: the greatest time, the later one winning a tie.
fn latest<'a, T>(facts: &'a [Fact], pick: impl Fn(&'a Fact) -> Option<T>) -> Option<T> {
    facts
        .iter()
        .filter_map(|fact| pick(fact).map(|found| (log_time(fact).unwrap_or(0), found)))
        .fold(None, |best: Option<(u64, T)>, (time, found)| match best {
            Some((best_time, _)) if best_time > time => best,
            _ => Some((time, found)),
        })
        .map(|(_, found)| found)
}

/// The item and the run from the latest started record of `stages`.
fn started_run(facts: &[Fact], stages: &[Stage]) -> Option<(Item, SpanRef)> {
    latest(facts, |fact| match fact {
        Fact::StageRunStarted(log) if stages.contains(&log.attributes.run.stage) => {
            log.concerns.clone().map(|run| (log.item.clone(), run))
        }
        _ => None,
    })
}

/// The run a fact attaches to, with its item and gaps: the latest started run of the stages,
/// else the placeholder run on the item of its latest fact.
fn run_or_placeholder(
    facts: &[Fact],
    stages: &[Stage],
    key: &ItemKey,
) -> Result<(Item, SpanRef, Vec<String>), Stopped> {
    if let Some((item, run)) = started_run(facts, stages) {
        return Ok((item, run, Vec::new()));
    }
    let item = facts
        .last()
        .map(|fact| fact.item().clone())
        .ok_or_else(|| Stopped::Hit(format!("the journal holds no fact for {key}")))?;
    Ok((
        item,
        placeholder(stages[0]),
        vec![RUN_UNRECORDED.to_owned()],
    ))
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
    let (item, run, gaps) = run_or_placeholder(&facts, &common.stages, &common.key)?;
    let requested = Fact::DecisionRequested(LogFact {
        item: item.clone(),
        time: at,
        concerns: Some(run),
        attributes: kinds::DecisionRequested {
            provenance: provenance(gaps.clone()),
            decision: Decision {
                kind: common.kind,
                required: true,
                place: common.place,
                url: common.url,
            },
        },
    });
    let request_id = requested
        .fact_id()
        .map(|id| id.to_string())
        .unwrap_or_default();
    let started = Fact::WaitStarted(LogFact {
        item,
        time: at,
        concerns: Some(SpanRef {
            span: SpanKind::Wait,
            local: vec!["human".to_owned(), request_id],
        }),
        attributes: kinds::WaitStarted {
            provenance: provenance(gaps),
            wait: catalogue::Wait {
                kind: WaitKind::Human,
            },
        },
    });
    write_all(&[requested, started], dir, origin, clock)
}

/// The judge whose confidence a decision of `kind` follows.
fn judge(kind: DecisionKind) -> Option<Judge> {
    match kind {
        DecisionKind::PlanApproval => Some(Judge::Plan),
        DecisionKind::DecompositionApproval => Some(Judge::Decomposition),
        DecisionKind::LandingApproval => Some(Judge::Landing),
        _ => None,
    }
}

/// A recorded request: its item, run, time, fact id and whether it was required.
struct Requested {
    item: Item,
    run: SpanRef,
    time: u64,
    id: String,
    required: bool,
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
    let request = latest(&facts, |fact| match fact {
        Fact::DecisionRequested(log)
            if log.attributes.decision.kind == common.kind
                && request_url
                    .is_none_or(|url| log.attributes.decision.url.as_deref() == Some(url)) =>
        {
            log.concerns.clone().map(|run| Requested {
                item: log.item.clone(),
                run,
                time: log.time,
                id: fact.fact_id().map(|id| id.to_string()).unwrap_or_default(),
                required: log.attributes.decision.required,
            })
        }
        _ => None,
    });
    if let Some(request) = &request
        && at < request.time
    {
        return Err(Unusable::new(format!(
            "--time is before the request's time, {} ns",
            request.time
        ))
        .into());
    }
    let confidence_fact = judge(common.kind).and_then(|judge| {
        latest(&facts, |fact| match fact {
            Fact::ConfidenceScored(log) if log.attributes.judge == judge => fact.fact_id(),
            _ => None,
        })
    });
    let (item, run, gaps, required) = match &request {
        Some(request) => (
            request.item.clone(),
            request.run.clone(),
            Vec::new(),
            request.required,
        ),
        None => {
            let (item, run, mut gaps) = run_or_placeholder(&facts, &common.stages, &common.key)?;
            gaps.insert(0, REQUEST_UNRECORDED.to_owned());
            (item, run, gaps, true)
        }
    };
    let taken = Fact::DecisionTaken(LogFact {
        item: item.clone(),
        time: at,
        concerns: Some(run),
        attributes: kinds::DecisionTaken {
            provenance: provenance(gaps),
            actor: Actor {
                kind: actor_kind,
                id: Some(actor),
            },
            decision: Decision {
                kind: common.kind,
                required,
                place: common.place,
                url: common.url,
            },
            verdict,
            answers_recommended: None,
            answers_other_option: None,
            answers_free_text: None,
            must_decide: None,
            assumptions_confirmed: None,
            assumptions_overruled: None,
            assumptions_silent: None,
            confidence_fact,
        },
    });
    let mut facts = vec![taken];
    if let Some(request) = request {
        facts.push(Fact::Wait(SpanFact {
            item,
            start: request.time,
            end: at,
            concerns: SpanConcerns {
                local: vec!["human".to_owned(), request.id],
                parent: None,
            },
            links: Vec::new(),
            attributes: kinds::Wait {
                provenance: provenance(Vec::new()),
                wait: catalogue::Wait {
                    kind: WaitKind::Human,
                },
            },
        }));
    }
    write_all(&facts, dir, origin, clock)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_runs_name_their_stage() {
        assert_eq!(
            placeholder(Stage::Decompose).local,
            ["unrecorded-decompose"]
        );
        assert_eq!(
            placeholder(Stage::AssessDecomposition).local,
            ["unrecorded-assess-decomposition"]
        );
    }

    #[test]
    fn judges_follow_the_approval_kind() {
        assert_eq!(judge(DecisionKind::PlanApproval), Some(Judge::Plan));
        assert_eq!(judge(DecisionKind::LandingApproval), Some(Judge::Landing));
        assert_eq!(judge(DecisionKind::QuestionRound), None);
        assert_eq!(judge(DecisionKind::DesignApproval), None);
    }
}
