//! The metrics ledger: every figure mintswarm reports, derived from facts by one definition that
//! the runner's `tool metrics report` runs now and the plane runs later.
//!
//! - [`fold`]: the facts of a journal read in write order, deduplicated into a [`Ledger`].
//! - [`items`]: each item's [`Status`], with an item that has not landed, or whose parent has
//!   not, in flight.
//! - [`figure`]: the [`Figure`] every definition gives, with its coverage and its newest fact.
//! - [`window`]: the report's [`Window`], its grouping and each figure's [`Attribution`].
//! - The figure definitions, each a type implementing [`Definition`] whose rustdoc states its
//!   definition, numerator, denominator, attribution, window and source facts:
//!   - [`tokens`]: the token classes per item and stage, and total context;
//!   - [`rounds`]: review, address and gate rounds, rounds to clean, round-cap stops, reverts
//!     and regressions;
//!   - [`tool_calls`]: the share of tool calls whose activity source is `unparsed`;
//!   - [`autonomy`]: the decision share, needed no correction, the question, answer and
//!     assumption drill-downs, the leading signals and the factory share;
//!   - [`confidence`]: the judges' confidence by band, over threshold, hard triggers and
//!     calibration pairs;
//!   - [`time`]: blocked, waiting to start, pipeline time and its parts, and the tree roll-up.
//! - [`render`]: the Markdown, JSON Lines and CSV forms of a [`Report`], each showing every
//!   figure's age against the report's time.
//!
//! [`report`] puts them together: for each group of the window, one [`Row`] per definition in
//! [`DEFINITIONS`], per definition and stage for a figure split by stage, or per definition and
//! name for a figure split by name, such as a hard trigger's, whose names are those its
//! contributions carry. A count whose
//! source the whole ledger never holds is unknown, with the gap [`figure::NEVER_RECORDED`],
//! rather than 0. Nothing here reads the journal or the clock; the caller passes the facts and
//! the report's time.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use mintswarm_domain::facts::catalogue::{
    Band, DecisionVerdict, GateVerdict, Judge, Stage, Trigger,
};
use mintswarm_domain::facts::ids::ItemKey;
use mintswarm_domain::facts::{Fact, LogFact, RootFact, SpanFact, kinds};

pub mod autonomy;
pub mod confidence;
pub mod figure;
pub mod fold;
pub mod items;
pub mod render;
pub mod rounds;
pub mod time;
pub mod tokens;
pub mod tool_calls;
pub mod window;

pub use figure::{Contribution, Coverage, Figure, Shape};
pub use fold::{Ledger, fold};
pub use items::{Status, items};
pub use window::{Attribution, By, Group, Window};

/// One figure's definition: what it counts and where each contribution is attributed.
pub trait Definition: Sync {
    /// The figure's name in a report, such as `review_rounds`.
    fn name(&self) -> String;

    /// The fact whose instant places a contribution in a window.
    fn attribution(&self) -> Attribution;

    /// Whether the value is the numerator itself or the numerator over the denominator.
    fn shape(&self) -> Shape;

    /// Whether the figure is reported per stage.
    fn per_stage(&self) -> bool {
        false
    }

    /// Whether the figure is reported per name its contributions carry in
    /// [`Contribution::split`], as `<name>_<split>`.
    fn per_name(&self) -> bool {
        false
    }

    /// Whether the ledger holds any fact this figure is derived from; a figure without is
    /// unknown, never 0.
    fn recorded(&self, ledger: &Ledger) -> bool;

    /// What each fact of the ledger gives the figure, across all windows.
    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>>;
}

/// Every figure definition, in report order.
pub static DEFINITIONS: &[&dyn Definition] = &[
    &tokens::TokenClass(tokens::Class::UncachedInput),
    &tokens::TokenClass(tokens::Class::CacheWrite),
    &tokens::TokenClass(tokens::Class::CacheRead),
    &tokens::TokenClass(tokens::Class::Output),
    &tokens::TotalContext,
    &rounds::ReviewRounds,
    &rounds::ReviewFindings(rounds::Severity::Blocker),
    &rounds::ReviewFindings(rounds::Severity::Major),
    &rounds::ReviewFindings(rounds::Severity::Minor),
    &rounds::ReviewFindings(rounds::Severity::Nit),
    &rounds::AddressRounds(Trigger::Pipeline),
    &rounds::AddressRounds(Trigger::Human),
    &rounds::AddressRounds(Trigger::Factory),
    &rounds::AddressRounds(Trigger::Retry),
    &rounds::GateRounds,
    &rounds::GateVerdicts(GateVerdict::Passed),
    &rounds::GateVerdicts(GateVerdict::Failed),
    &rounds::RoundsToClean,
    &rounds::RoundCapStops(DecisionVerdict::Continue),
    &rounds::RoundCapStops(DecisionVerdict::Accept),
    &rounds::Reverts,
    &rounds::Regressions,
    &tool_calls::UnparsedShare,
    &autonomy::DecisionShare(autonomy::Policy::Required),
    &autonomy::DecisionShare(autonomy::Policy::Discretionary),
    &autonomy::NeededNoCorrection,
    &autonomy::QuestionsPerRound(autonomy::Count::Questions),
    &autonomy::QuestionsPerRound(autonomy::Count::MustDecide),
    &autonomy::QuestionsPerItem(autonomy::Count::Questions),
    &autonomy::QuestionsPerItem(autonomy::Count::MustDecide),
    &autonomy::Answers(autonomy::AnswerKind::Recommended),
    &autonomy::Answers(autonomy::AnswerKind::OtherOption),
    &autonomy::Answers(autonomy::AnswerKind::FreeText),
    &autonomy::Assumptions(autonomy::Subject::Plan, autonomy::Fate::Confirmed),
    &autonomy::Assumptions(autonomy::Subject::Plan, autonomy::Fate::Overruled),
    &autonomy::Assumptions(autonomy::Subject::Plan, autonomy::Fate::Silent),
    &autonomy::Assumptions(autonomy::Subject::Pr, autonomy::Fate::Confirmed),
    &autonomy::Assumptions(autonomy::Subject::Pr, autonomy::Fate::Overruled),
    &autonomy::Assumptions(autonomy::Subject::Pr, autonomy::Fate::Silent),
    &autonomy::ShadowAgreement(Judge::Plan),
    &autonomy::ShadowAgreement(Judge::Landing),
    &autonomy::ShadowAgreement(Judge::Decomposition),
    &autonomy::RecommendationTaken,
    &autonomy::FactoryShare,
    &confidence::ConfidenceBand(Judge::Plan, Band::Safe),
    &confidence::ConfidenceBand(Judge::Plan, Band::LikelySafe),
    &confidence::ConfidenceBand(Judge::Plan, Band::NeedsReview),
    &confidence::ConfidenceBand(Judge::Plan, Band::Uncertain),
    &confidence::ConfidenceBand(Judge::Plan, Band::Blocked),
    &confidence::ConfidenceBand(Judge::Landing, Band::Safe),
    &confidence::ConfidenceBand(Judge::Landing, Band::LikelySafe),
    &confidence::ConfidenceBand(Judge::Landing, Band::NeedsReview),
    &confidence::ConfidenceBand(Judge::Landing, Band::Uncertain),
    &confidence::ConfidenceBand(Judge::Landing, Band::Blocked),
    &confidence::ConfidenceBand(Judge::Decomposition, Band::Safe),
    &confidence::ConfidenceBand(Judge::Decomposition, Band::LikelySafe),
    &confidence::ConfidenceBand(Judge::Decomposition, Band::NeedsReview),
    &confidence::ConfidenceBand(Judge::Decomposition, Band::Uncertain),
    &confidence::ConfidenceBand(Judge::Decomposition, Band::Blocked),
    &confidence::OverThreshold(Judge::Plan),
    &confidence::OverThreshold(Judge::Landing),
    &confidence::OverThreshold(Judge::Decomposition),
    &confidence::HardTriggers(Judge::Plan),
    &confidence::HardTriggers(Judge::Landing),
    &confidence::HardTriggers(Judge::Decomposition),
    &confidence::CalibrationPairs(Judge::Plan),
    &confidence::CalibrationPairs(Judge::Landing),
    &confidence::CalibrationPairs(Judge::Decomposition),
    &time::Blocked,
    &time::WaitingToStart,
    &time::PipelineTime(time::Part::Whole),
    &time::PipelineTime(time::Part::Running),
    &time::PipelineTime(time::Part::HumanWait),
    &time::PipelineTime(time::Part::RunnerWait),
    &time::PipelineTime(time::Part::Other),
    &time::TreeTime,
];

/// One figure of one group, and of one stage for a figure split by stage. A figure split by name
/// has its name in `figure`, as `<name>_<split>`, and no stage.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub group: Group,
    /// The item's status, when the report is by item.
    pub status: Option<Status>,
    pub stage: Option<Stage>,
    pub figure: String,
    pub value: Figure,
}

/// The figures of a window, by a grouping.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub window: Window,
    pub by: By,
    /// By group, then in [`DEFINITIONS`] order, a figure split by stage in stage order and a
    /// figure split by name in name order.
    pub rows: Vec<Row>,
}

/// The report of `ledger` over `window`, grouped `by` item, stage or week. The groups are those
/// some figure has a contribution in the window for; by stage there is the one group `all`.
pub fn report(ledger: &Ledger, window: &Window, by: By) -> Report {
    let statuses: HashMap<ItemKey, Status> = items(ledger).into_iter().collect();
    let mut groups = BTreeSet::new();
    let table: Vec<_> = DEFINITIONS
        .iter()
        .map(|definition| {
            let attribution = definition.attribution();
            let mut buckets: BTreeMap<Group, Vec<Contribution<'_>>> = BTreeMap::new();
            for contribution in definition.contributions(ledger) {
                let Some(at) = contribution
                    .at
                    .or_else(|| attribution.instant(contribution.fact))
                else {
                    continue;
                };
                if window.contains(at) {
                    let group = Group::of(by, contribution.fact, at);
                    buckets.entry(group).or_default().push(contribution);
                }
            }
            groups.extend(buckets.keys().cloned());
            (*definition, definition.recorded(ledger), buckets)
        })
        .collect();
    let mut rows = Vec::new();
    for group in groups {
        let status = match &group {
            Group::Item(key) => statuses.get(key).copied(),
            _ => None,
        };
        let mut push = |stage, figure, value| {
            rows.push(Row {
                group: group.clone(),
                status,
                stage,
                figure,
                value,
            });
        };
        for (definition, recorded, buckets) in &table {
            let mine: Vec<&Contribution<'_>> = buckets
                .get(&group)
                .map(|b| b.iter().collect())
                .unwrap_or_default();
            if definition.per_stage() {
                let mut by_stage: BTreeMap<usize, Vec<&Contribution<'_>>> = BTreeMap::new();
                for contribution in mine {
                    if let Some(at) = contribution
                        .stage
                        .and_then(|s| Stage::ALL.iter().position(|x| *x == s))
                    {
                        by_stage.entry(at).or_default().push(contribution);
                    }
                }
                for (at, of_stage) in by_stage {
                    let value = Figure::of(definition.shape(), &of_stage);
                    push(Some(Stage::ALL[at]), definition.name(), value);
                }
            } else if definition.per_name() {
                let mut by_name: BTreeMap<&str, Vec<&Contribution<'_>>> = BTreeMap::new();
                for contribution in mine {
                    if let Some(split) = &contribution.split {
                        by_name.entry(split).or_default().push(contribution);
                    }
                }
                for (split, of_name) in by_name {
                    let value = Figure::of(definition.shape(), &of_name);
                    push(None, format!("{}_{split}", definition.name()), value);
                }
            } else if *recorded {
                push(
                    None,
                    definition.name(),
                    Figure::of(definition.shape(), &mine),
                );
            } else {
                push(None, definition.name(), Figure::never_recorded());
            }
        }
    }
    Report {
        window: window.clone(),
        by,
        rows,
    }
}

/// The stage-run spans of `ledger`, each with its fact.
pub(crate) fn stage_runs(
    ledger: &Ledger,
) -> impl Iterator<Item = (&Fact, &SpanFact<kinds::StageRun>)> {
    ledger.facts().iter().filter_map(|fact| match fact {
        Fact::StageRun(run) => Some((fact, run)),
        _ => None,
    })
}

/// The stage-run spans of `ledger` of `stage`.
pub(crate) fn runs_of(
    ledger: &Ledger,
    stage: Stage,
) -> impl Iterator<Item = (&Fact, &SpanFact<kinds::StageRun>)> {
    stage_runs(ledger).filter(move |(_, run)| run.attributes.run.stage == stage)
}

/// A value's serde spelling, such as `needs_input`.
pub(crate) fn spelling<T: serde::Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(text)) => text,
        _ => String::new(),
    }
}

/// The `decision_taken` logs of `ledger`, each with its fact.
pub(crate) fn decisions(
    ledger: &Ledger,
) -> impl Iterator<Item = (&Fact, &LogFact<kinds::DecisionTaken>)> {
    ledger.facts().iter().filter_map(|fact| match fact {
        Fact::DecisionTaken(log) => Some((fact, log)),
        _ => None,
    })
}

/// The `confidence_scored` logs of `ledger`, each with its fact.
pub(crate) fn scores(
    ledger: &Ledger,
) -> impl Iterator<Item = (&Fact, &LogFact<kinds::ConfidenceScored>)> {
    ledger.facts().iter().filter_map(|fact| match fact {
        Fact::ConfidenceScored(log) => Some((fact, log)),
        _ => None,
    })
}

/// The roots of the items of `ledger` that have landed, each with its fact, in ledger order.
pub(crate) fn landed_roots(ledger: &Ledger) -> Vec<(&Fact, &RootFact<kinds::ItemRoot>)> {
    let landed: BTreeSet<ItemKey> = items(ledger)
        .into_iter()
        .filter(|(_, status)| matches!(status, Status::Landed { .. }))
        .map(|(key, _)| key)
        .collect();
    ledger
        .facts()
        .iter()
        .filter_map(|fact| match fact {
            Fact::ItemRoot(root) if landed.contains(root.item.key()) => Some((fact, root)),
            _ => None,
        })
        .collect()
}
