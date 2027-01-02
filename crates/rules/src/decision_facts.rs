//! The decision facts rule: a decision's request with its wait, and the decision taken with the
//! `human` wait span, built from the facts already recorded about the item. `mintswarm-runner
//! tool fact request` and `tool fact decision` build them over the fact journal, and the plane
//! builds them over its facts table, so both derive the same fact and span ids.
//!
//! - **The run.** [`request`] attaches to the item's latest `stage_run_started` whose stage is
//!   one of the stages given ([`started_run`]). Without one it attaches to the placeholder run of
//!   the first stage ([`placeholder`]), whose `local` is `["unrecorded-<stage>"]`, adding the gap
//!   [`RUN_UNRECORDED`] ([`run_or_placeholder`]).
//! - **The request.** [`decision`] takes the item's latest `decision_requested` of the kind,
//!   whose URL is the request URL when one is given ([`requested`]), with the run it concerns,
//!   its time and its fact id. A time before the request's is [`DecisionError::BeforeRequest`].
//!   With the request, the decision goes on its run and is followed by the `human` `wait` span
//!   from the request to the decision, whose `local` is `["human", <request fact id>]`. Without
//!   one, it goes on [`run_or_placeholder`]'s run with the gap [`REQUEST_UNRECORDED`] first, and
//!   no wait span.
//! - **The confidence.** `mintswarm.decision.confidence_fact` is the fact id of the item's latest
//!   `confidence_scored` whose judge follows the kind ([`judge`], [`confidence_fact`]), left out
//!   without one, whether or not the request is found.
//! - **The item.** Given no item, a fact goes on the request's item, else the run's, else the
//!   item of the latest fact; with none of those it is [`DecisionError::NoItem`]. Given one, as
//!   the plane gives the ingested issue's, every fact goes on that item. The ids derive from the
//!   item's key only, so the item's kind and components never change them.
//! - **Latest** is the greatest fact time, the later fact in the order given winning a tie
//!   ([`latest`]).
//!
//! Every fact [`decision`] builds is `live`, from the source the caller gives ([`provenance`]).
//! [`decision_with`] builds the same facts with the provenance of a [`DecisionOrigin`]: the fact
//! backfill's is `reconstructed`, and when the trail does not show who decided, the actor's id
//! is left out and the gap [`ACTOR_UNKNOWN`] follows the run and request gaps. Neither changes a
//! fact or span id.

use mintswarm_domain::facts::catalogue::{
    self, Actor, ActorKind, Decision, DecisionKind, DecisionVerdict, DecisionWhere, Judge,
    Provenance, ProvenanceKind, ProvenanceSource, Stage, WaitKind,
};
use mintswarm_domain::facts::ids::{FactId, SpanKind};
use mintswarm_domain::facts::{Fact, Item, LogFact, SpanConcerns, SpanFact, SpanRef, kinds};

/// The gap of a fact whose stage run was not recorded.
pub const RUN_UNRECORDED: &str = "run_unrecorded";

/// The gap of a decision whose request was not recorded.
pub const REQUEST_UNRECORDED: &str = "request_unrecorded";

/// The gap of a decision whose actor the record it was read from does not show.
pub const ACTOR_UNKNOWN: &str = "decision_actor_unknown";

/// The prefix of a placeholder run's `local` part.
pub const PLACEHOLDER_PREFIX: &str = "unrecorded-";

/// Why no fact was built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecisionError {
    /// No item was given and the facts name none, so there is no item to write.
    NoItem,
    /// The decision's time is before its request's, in Unix nanoseconds.
    BeforeRequest {
        /// The request's time.
        request: u64,
    },
}

impl std::fmt::Display for DecisionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecisionError::NoItem => f.write_str("no fact names the item"),
            DecisionError::BeforeRequest { request } => {
                write!(
                    f,
                    "the decision's time is before the request's time, {request} ns"
                )
            }
        }
    }
}

impl std::error::Error for DecisionError {}

/// The provenance of every decision fact: `live`, from `source`, with `gaps` when there are any.
pub fn provenance(source: ProvenanceSource, gaps: Vec<String>) -> Provenance {
    provenance_of(ProvenanceKind::Live, source, gaps)
}

/// Where a decision's facts come from: their provenance kind, and whether the actor is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecisionOrigin {
    /// `live` for a writer at the time of the decision, `reconstructed` for the backfill.
    pub kind: ProvenanceKind,
    /// Whether the record shows who decided; when it does not, the actor's id is left out and
    /// the decision carries the gap [`ACTOR_UNKNOWN`].
    pub actor_known: bool,
}

impl DecisionOrigin {
    /// A live writer's, which knows its actor: what [`decision`] builds with.
    pub const LIVE: DecisionOrigin = DecisionOrigin {
        kind: ProvenanceKind::Live,
        actor_known: true,
    };
}

/// The provenance of kind `kind`, from `source`, with `gaps` when there are any.
fn provenance_of(kind: ProvenanceKind, source: ProvenanceSource, gaps: Vec<String>) -> Provenance {
    Provenance {
        kind,
        source,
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

/// The judge whose confidence a decision of `kind` follows: `plan_approval` the plan judge,
/// `decomposition_approval` the decomposition judge, `landing_approval` the landing judge.
pub fn judge(kind: DecisionKind) -> Option<Judge> {
    match kind {
        DecisionKind::PlanApproval => Some(Judge::Plan),
        DecisionKind::DecompositionApproval => Some(Judge::Decomposition),
        DecisionKind::LandingApproval => Some(Judge::Landing),
        _ => None,
    }
}

/// The time of a log fact the rule reads, `None` for any other.
fn log_time(fact: &Fact) -> Option<u64> {
    Some(match fact {
        Fact::StageRunStarted(log) => log.time,
        Fact::DecisionRequested(log) => log.time,
        Fact::ConfidenceScored(log) => log.time,
        _ => return None,
    })
}

/// The latest of `facts` that `pick` takes: the greatest time, the later one winning a tie.
pub fn latest<'a, T>(facts: &'a [Fact], pick: impl Fn(&'a Fact) -> Option<T>) -> Option<T> {
    facts
        .iter()
        .filter_map(|fact| pick(fact).map(|found| (log_time(fact).unwrap_or(0), found)))
        .fold(None, |best: Option<(u64, T)>, (time, found)| match best {
            Some((best_time, _)) if best_time > time => best,
            _ => Some((time, found)),
        })
        .map(|(_, found)| found)
}

/// The item and the run of the latest started record of `stages`.
pub fn started_run(facts: &[Fact], stages: &[Stage]) -> Option<(Item, SpanRef)> {
    latest(facts, |fact| match fact {
        Fact::StageRunStarted(log) if stages.contains(&log.attributes.run.stage) => {
            log.concerns.clone().map(|run| (log.item.clone(), run))
        }
        _ => None,
    })
}

/// The run a fact attaches to, with its item and gaps: the latest started run of `stages`, else
/// the placeholder run of the first stage with [`RUN_UNRECORDED`]. The item is `item` when given,
/// else the run's, else that of the latest of `facts`; `None` when there is none.
pub fn run_or_placeholder(
    facts: &[Fact],
    stages: &[Stage],
    item: Option<&Item>,
) -> Option<(Item, SpanRef, Vec<String>)> {
    if let Some((found, run)) = started_run(facts, stages) {
        return Some((item.cloned().unwrap_or(found), run, Vec::new()));
    }
    let item = item
        .cloned()
        .or_else(|| facts.last().map(|fact| fact.item().clone()))?;
    let stage = stages.first().copied()?;
    Some((item, placeholder(stage), vec![RUN_UNRECORDED.to_owned()]))
}

/// A recorded request: its item, the run it concerns, its time, its fact id and whether it was
/// required.
#[derive(Clone, Debug, PartialEq)]
pub struct Requested {
    /// The request's item.
    pub item: Item,
    /// The run the request concerns.
    pub run: SpanRef,
    /// Its time, in Unix nanoseconds.
    pub time: u64,
    /// Its fact id.
    pub id: String,
    /// Whether the decision was required.
    pub required: bool,
}

/// The item's latest `decision_requested` of `kind`, whose URL is `url` when one is given.
pub fn requested(facts: &[Fact], kind: DecisionKind, url: Option<&str>) -> Option<Requested> {
    latest(facts, |fact| match fact {
        Fact::DecisionRequested(log)
            if log.attributes.decision.kind == kind
                && url.is_none_or(|url| log.attributes.decision.url.as_deref() == Some(url)) =>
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
    })
}

/// The fact id of the item's latest `confidence_scored` whose judge follows `kind`; `None`
/// without one, or for a kind no judge follows.
pub fn confidence_fact(facts: &[Fact], kind: DecisionKind) -> Option<FactId> {
    let judge = judge(kind)?;
    latest(facts, |fact| match fact {
        Fact::ConfidenceScored(log) if log.attributes.judge == judge => fact.fact_id(),
        _ => None,
    })
}

/// What a request is: its kind, stages, URL and place, its time, the source of its provenance,
/// and the item when the caller gives it.
#[derive(Clone, Debug)]
pub struct RequestInput<'a> {
    /// The `mintswarm.decision.kind`.
    pub kind: DecisionKind,
    /// The stages whose latest started run the request attaches to; the first names the
    /// placeholder run.
    pub stages: &'a [Stage],
    /// The request's URL.
    pub url: Option<String>,
    /// Where it is decided.
    pub place: DecisionWhere,
    /// Its time, in Unix nanoseconds.
    pub time: u64,
    /// The writer's provenance source.
    pub source: ProvenanceSource,
    /// The item every fact goes on; `None` takes it from `facts`.
    pub item: Option<&'a Item>,
}

/// The `decision_requested` (`mintswarm.decision.required` true) of `input` and its
/// `wait_started` on the wait whose `local` is `["human", <request fact id>]`, over the item's
/// `facts`.
///
/// # Errors
///
/// [`DecisionError::NoItem`] when no item is given and `facts` is empty.
pub fn request(facts: &[Fact], input: &RequestInput<'_>) -> Result<[Fact; 2], DecisionError> {
    let (item, run, gaps) =
        run_or_placeholder(facts, input.stages, input.item).ok_or(DecisionError::NoItem)?;
    let requested = Fact::DecisionRequested(LogFact {
        item: item.clone(),
        time: input.time,
        concerns: Some(run),
        attributes: kinds::DecisionRequested {
            provenance: provenance(input.source, gaps.clone()),
            decision: Decision {
                kind: input.kind,
                required: true,
                place: input.place,
                url: input.url.clone(),
            },
        },
    });
    let request_id = requested
        .fact_id()
        .map(|id| id.to_string())
        .unwrap_or_default();
    let started = Fact::WaitStarted(LogFact {
        item,
        time: input.time,
        concerns: Some(SpanRef {
            span: SpanKind::Wait,
            local: vec!["human".to_owned(), request_id],
        }),
        attributes: kinds::WaitStarted {
            provenance: provenance(input.source, gaps),
            wait: catalogue::Wait {
                kind: WaitKind::Human,
            },
        },
    });
    Ok([requested, started])
}

/// What a decision is: the request's fields, the request URL it answers, its time, its actor and
/// verdict, the source of its provenance, and the item when the caller gives it.
#[derive(Clone, Debug)]
pub struct DecisionInput<'a> {
    /// The `mintswarm.decision.kind`.
    pub kind: DecisionKind,
    /// The stages whose latest started run a decision without its request attaches to.
    pub stages: &'a [Stage],
    /// The decision's URL.
    pub url: Option<String>,
    /// Where it was decided.
    pub place: DecisionWhere,
    /// The URL of the request it answers; `None` takes the latest request of the kind.
    pub request_url: Option<&'a str>,
    /// Its time, in Unix nanoseconds.
    pub time: u64,
    /// Who decided: their kind.
    pub actor_kind: ActorKind,
    /// Who decided: their login.
    pub actor: String,
    /// The verdict.
    pub verdict: DecisionVerdict,
    /// The writer's provenance source.
    pub source: ProvenanceSource,
    /// The item every fact goes on; `None` takes it from `facts`.
    pub item: Option<&'a Item>,
}

/// The `decision_taken` of `input` and, when its request is among the item's `facts`, the
/// `human` `wait` span from the request to the decision, as the module doc describes.
///
/// # Errors
///
/// [`DecisionError::BeforeRequest`] when the decision's time is before its request's, and
/// [`DecisionError::NoItem`] when there is no request, no item is given and `facts` is empty.
pub fn decision(facts: &[Fact], input: &DecisionInput<'_>) -> Result<Vec<Fact>, DecisionError> {
    decision_with(facts, input, &DecisionOrigin::LIVE)
}

/// [`decision`] with the provenance of `origin`: every fact is of `origin.kind` from
/// `input.source`, and with an unknown actor the `decision_taken` has no actor id and the gap
/// [`ACTOR_UNKNOWN`] after the run and request gaps. The fact and span ids are [`decision`]'s.
///
/// # Errors
///
/// As [`decision`].
pub fn decision_with(
    facts: &[Fact],
    input: &DecisionInput<'_>,
    origin: &DecisionOrigin,
) -> Result<Vec<Fact>, DecisionError> {
    let request = requested(facts, input.kind, input.request_url);
    if let Some(request) = &request
        && input.time < request.time
    {
        return Err(DecisionError::BeforeRequest {
            request: request.time,
        });
    }
    let confidence_fact = confidence_fact(facts, input.kind);
    let (item, run, mut gaps, required) = match &request {
        Some(request) => (
            input.item.cloned().unwrap_or_else(|| request.item.clone()),
            request.run.clone(),
            Vec::new(),
            request.required,
        ),
        None => {
            let (item, run, mut gaps) =
                run_or_placeholder(facts, input.stages, input.item).ok_or(DecisionError::NoItem)?;
            gaps.insert(0, REQUEST_UNRECORDED.to_owned());
            (item, run, gaps, true)
        }
    };
    if !origin.actor_known {
        gaps.push(ACTOR_UNKNOWN.to_owned());
    }
    let taken = Fact::DecisionTaken(LogFact {
        item: item.clone(),
        time: input.time,
        concerns: Some(run),
        attributes: kinds::DecisionTaken {
            provenance: provenance_of(origin.kind, input.source, gaps),
            actor: Actor {
                kind: input.actor_kind,
                id: origin.actor_known.then(|| input.actor.clone()),
            },
            decision: Decision {
                kind: input.kind,
                required,
                place: input.place,
                url: input.url.clone(),
            },
            verdict: input.verdict,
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
    let mut built = vec![taken];
    if let Some(request) = request {
        built.push(Fact::Wait(SpanFact {
            item,
            start: request.time,
            end: input.time,
            concerns: SpanConcerns {
                local: vec!["human".to_owned(), request.id],
                parent: None,
            },
            links: Vec::new(),
            attributes: kinds::Wait {
                provenance: provenance_of(origin.kind, input.source, Vec::new()),
                wait: catalogue::Wait {
                    kind: WaitKind::Human,
                },
            },
        }));
    }
    Ok(built)
}
