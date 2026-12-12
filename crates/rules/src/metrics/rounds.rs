//! The round and quality figures: review, address and gate rounds, rounds to clean, round-cap
//! stops, and reverts and regressions of landed items.
//!
//! Each is defined over the keys the catalogue has. A figure whose source the ledger holds no
//! fact of reads unknown, with the gap `never_recorded`, until its writers run, and a sum over
//! an optional stage result key is unknown when a contributing run lacks the key.

use std::collections::HashMap;

use mintswarm_domain::facts::catalogue::{
    DecisionKind, DecisionVerdict, GateVerdict, Stage, StageResult, Trigger,
};
use mintswarm_domain::facts::ids::ItemKey;
use mintswarm_domain::facts::{Fact, SpanFact, kinds};

use super::figure::{Contribution, MISSING_KEY, Shape};
use super::items::{Status, items};
use super::window::Attribution;
use super::{Definition, Ledger, runs_of, spelling};

/// A review finding's severity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Blocker,
    Major,
    Minor,
    Nit,
}

impl Severity {
    const ALL: [Severity; 4] = [
        Severity::Blocker,
        Severity::Major,
        Severity::Minor,
        Severity::Nit,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Severity::Blocker => "blocker",
            Severity::Major => "major",
            Severity::Minor => "minor",
            Severity::Nit => "nit",
        }
    }

    /// The run's findings of this severity, when recorded.
    fn of(self, result: &StageResult) -> Option<u32> {
        match self {
            Severity::Blocker => result.findings_blocker,
            Severity::Major => result.findings_major,
            Severity::Minor => result.findings_minor,
            Severity::Nit => result.findings_nit,
        }
    }
}

/// `review_rounds`: how many review rounds ran.
///
/// - **Definition:** the count of `review` stage runs.
/// - **Numerator:** that count; it is the value.
/// - **Denominator:** the same runs.
/// - **Attribution:** each run at its end.
/// - **Window:** runs that ended in the window, by item, stage or week.
/// - **Source facts:** `stage_run` spans of stage `review`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReviewRounds;

impl Definition for ReviewRounds {
    fn name(&self) -> String {
        "review_rounds".to_owned()
    }

    fn attribution(&self) -> Attribution {
        Attribution::RunEnd
    }

    fn shape(&self) -> Shape {
        Shape::Amount
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        runs_of(ledger, Stage::Review).next().is_some()
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        runs_of(ledger, Stage::Review)
            .map(|(fact, _)| Contribution::one(fact, Ok(1.0)))
            .collect()
    }
}

/// `review_findings_<severity>`: the findings review rounds reported, of one severity.
///
/// - **Definition:** the sum over `review` stage runs of `mintswarm.result.findings.<severity>`,
///   for blocker, major, minor and nit; unknown, with the gap `missing_key`, when a run lacks
///   the key.
/// - **Numerator:** that sum; it is the value.
/// - **Denominator:** the review runs summed.
/// - **Attribution:** each run at its end.
/// - **Window:** runs that ended in the window, by item, stage or week.
/// - **Source facts:** `stage_run` spans of stage `review`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReviewFindings(pub Severity);

impl Definition for ReviewFindings {
    fn name(&self) -> String {
        format!("review_findings_{}", self.0.as_str())
    }

    fn attribution(&self) -> Attribution {
        Attribution::RunEnd
    }

    fn shape(&self) -> Shape {
        Shape::Amount
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        runs_of(ledger, Stage::Review).next().is_some()
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        runs_of(ledger, Stage::Review)
            .map(|(fact, run)| {
                let found = self.0.of(&run.attributes.result);
                Contribution::one(fact, found.map(f64::from).ok_or(MISSING_KEY))
            })
            .collect()
    }
}

/// `address_rounds_<trigger>`: how many address rounds ran, by what started them.
///
/// - **Definition:** the count of `address` stage runs whose `mintswarm.trigger` is the
///   trigger: pipeline, human, factory or retry. Review findings and gate failures both start
///   a `factory` round.
/// - **Numerator:** that count; it is the value.
/// - **Denominator:** the same runs.
/// - **Attribution:** each run at its end.
/// - **Window:** runs that ended in the window, by item, stage or week.
/// - **Source facts:** `stage_run` spans of stage `address`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddressRounds(pub Trigger);

impl Definition for AddressRounds {
    fn name(&self) -> String {
        format!("address_rounds_{}", spelling(&self.0))
    }

    fn attribution(&self) -> Attribution {
        Attribution::RunEnd
    }

    fn shape(&self) -> Shape {
        Shape::Amount
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        runs_of(ledger, Stage::Address).next().is_some()
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        runs_of(ledger, Stage::Address)
            .filter(|(_, run)| run.attributes.run.trigger == self.0)
            .map(|(fact, _)| Contribution::one(fact, Ok(1.0)))
            .collect()
    }
}

/// `gate_rounds`: how many gate rounds ran.
///
/// - **Definition:** the count of `gates` stage runs.
/// - **Numerator:** that count; it is the value.
/// - **Denominator:** the same runs.
/// - **Attribution:** each run at its end.
/// - **Window:** runs that ended in the window, by item, stage or week.
/// - **Source facts:** `stage_run` spans of stage `gates`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GateRounds;

impl Definition for GateRounds {
    fn name(&self) -> String {
        "gate_rounds".to_owned()
    }

    fn attribution(&self) -> Attribution {
        Attribution::RunEnd
    }

    fn shape(&self) -> Shape {
        Shape::Amount
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        runs_of(ledger, Stage::Gates).next().is_some()
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        runs_of(ledger, Stage::Gates)
            .map(|(fact, _)| Contribution::one(fact, Ok(1.0)))
            .collect()
    }
}

/// `gate_rounds_<verdict>`: how many gate rounds passed, or failed.
///
/// - **Definition:** the count of `gates` stage runs whose `mintswarm.result.gate_verdict` is
///   the verdict, passed or failed; unknown, with the gap `missing_key`, when a run lacks the
///   key.
/// - **Numerator:** that count; it is the value.
/// - **Denominator:** the gate runs read.
/// - **Attribution:** each run at its end.
/// - **Window:** runs that ended in the window, by item, stage or week.
/// - **Source facts:** `stage_run` spans of stage `gates`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GateVerdicts(pub GateVerdict);

impl Definition for GateVerdicts {
    fn name(&self) -> String {
        format!("gate_rounds_{}", spelling(&self.0))
    }

    fn attribution(&self) -> Attribution {
        Attribution::RunEnd
    }

    fn shape(&self) -> Shape {
        Shape::Amount
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        runs_of(ledger, Stage::Gates).next().is_some()
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        runs_of(ledger, Stage::Gates)
            .map(|(fact, run)| {
                let verdict = run.attributes.result.gate_verdict;
                let part = verdict.map(|v| f64::from(u8::from(v == self.0)));
                Contribution::one(fact, part.ok_or(MISSING_KEY))
            })
            .collect()
    }
}

/// `rounds_to_clean`: how many review rounds a change needs before nothing is left to fix.
///
/// - **Definition:** the mean, over items with a clean review round, of the review rounds up to
///   and including the item's first clean one, a round whose four findings keys are all 0; an
///   item whose rounds lack a findings key before that is unknown, with the gap `missing_key`.
/// - **Numerator:** the sum of those rounds.
/// - **Denominator:** the items counted.
/// - **Attribution:** each item at the end of its first clean review run.
/// - **Window:** items whose first clean review ended in the window, by item, stage or week.
/// - **Source facts:** `stage_run` spans of stage `review`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoundsToClean;

impl Definition for RoundsToClean {
    fn name(&self) -> String {
        "rounds_to_clean".to_owned()
    }

    fn attribution(&self) -> Attribution {
        Attribution::RunEnd
    }

    fn shape(&self) -> Shape {
        Shape::Ratio
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        runs_of(ledger, Stage::Review).next().is_some()
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        type Run<'a> = (&'a Fact, &'a SpanFact<kinds::StageRun>);
        let mut by_item: HashMap<&ItemKey, Vec<Run<'a>>> = HashMap::new();
        for run in runs_of(ledger, Stage::Review) {
            by_item.entry(run.1.item.key()).or_default().push(run);
        }
        let mut out = Vec::new();
        for key in ledger.items() {
            let Some(runs) = by_item.get_mut(key) else {
                continue;
            };
            runs.sort_by_key(|(_, run)| run.end);
            for (index, (fact, run)) in runs.iter().enumerate() {
                let counts = Severity::ALL.map(|s| s.of(&run.attributes.result));
                let earlier = runs[..index].iter().map(|(fact, _)| *fact).collect();
                let numerator = if counts.contains(&None) {
                    Err(MISSING_KEY)
                } else if counts.iter().all(|c| *c == Some(0)) {
                    Ok((index + 1) as f64)
                } else {
                    continue;
                };
                out.push(Contribution {
                    also: earlier,
                    ..Contribution::one(fact, numerator)
                });
                break;
            }
        }
        out
    }
}

/// `round_cap_stops_<answer>`: how many stops at the round cap were answered continue, or
/// accept.
///
/// - **Definition:** the count of `decision_taken` facts of kind `round_cap` whose verdict is
///   the answer, continue or accept.
/// - **Numerator:** that count; it is the value.
/// - **Denominator:** the same decisions.
/// - **Attribution:** each decision at the time it was taken.
/// - **Window:** decisions taken in the window, by item, stage or week.
/// - **Source facts:** `decision_taken` logs of kind `round_cap`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoundCapStops(pub DecisionVerdict);

impl RoundCapStops {
    /// The round-cap decisions of `ledger`.
    fn stops(ledger: &Ledger) -> impl Iterator<Item = (&Fact, &kinds::DecisionTaken)> {
        ledger.facts().iter().filter_map(|fact| match fact {
            Fact::DecisionTaken(log) if log.attributes.decision.kind == DecisionKind::RoundCap => {
                Some((fact, &log.attributes))
            }
            _ => None,
        })
    }
}

impl Definition for RoundCapStops {
    fn name(&self) -> String {
        format!("round_cap_stops_{}", spelling(&self.0))
    }

    fn attribution(&self) -> Attribution {
        Attribution::Taken
    }

    fn shape(&self) -> Shape {
        Shape::Amount
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        Self::stops(ledger).next().is_some()
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        Self::stops(ledger)
            .filter(|(_, decision)| decision.verdict == self.0)
            .map(|(fact, _)| Contribution::one(fact, Ok(1.0)))
            .collect()
    }
}

/// `reverts`: the share of landed items whose PR was reverted.
///
/// - **Definition:** of the items landed, those with a `pr_reverted` fact, over all of them.
/// - **Numerator:** the landed items with a `pr_reverted` fact.
/// - **Denominator:** the landed items.
/// - **Attribution:** each item at its landing, its root's end.
/// - **Window:** items that landed in the window, by item, stage or week.
/// - **Source facts:** `item_root` spans and `pr_reverted` logs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reverts;

impl Definition for Reverts {
    fn name(&self) -> String {
        "reverts".to_owned()
    }

    fn attribution(&self) -> Attribution {
        Attribution::Landing
    }

    fn shape(&self) -> Shape {
        Shape::Ratio
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        ledger
            .facts()
            .iter()
            .any(|fact| matches!(fact, Fact::PrReverted(_)))
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        landed(ledger, |fact| match fact {
            Fact::PrReverted(log) => Some(log.item.key()),
            _ => None,
        })
    }
}

/// `regressions`: the share of landed items another item was linked as a regression of.
///
/// - **Definition:** of the items landed, those named by a `regression_linked` fact's
///   `mintswarm.regression.of`, over all of them.
/// - **Numerator:** the landed items with a regression linked.
/// - **Denominator:** the landed items.
/// - **Attribution:** each item at its landing, its root's end.
/// - **Window:** items that landed in the window, by item, stage or week.
/// - **Source facts:** `item_root` spans and `regression_linked` logs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Regressions;

impl Definition for Regressions {
    fn name(&self) -> String {
        "regressions".to_owned()
    }

    fn attribution(&self) -> Attribution {
        Attribution::Landing
    }

    fn shape(&self) -> Shape {
        Shape::Ratio
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        ledger
            .facts()
            .iter()
            .any(|fact| matches!(fact, Fact::RegressionLinked(_)))
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        landed(ledger, |fact| match fact {
            Fact::RegressionLinked(log) => Some(&log.attributes.of),
            _ => None,
        })
    }
}

/// One contribution per landed item's root: 1 when a fact `marks` names the item, with those
/// facts, else 0.
fn landed<'a>(
    ledger: &'a Ledger,
    marks: impl Fn(&'a Fact) -> Option<&'a ItemKey>,
) -> Vec<Contribution<'a>> {
    let mut marked: HashMap<&ItemKey, Vec<&Fact>> = HashMap::new();
    for fact in ledger.facts() {
        if let Some(key) = marks(fact) {
            marked.entry(key).or_default().push(fact);
        }
    }
    let landed: Vec<ItemKey> = items(ledger)
        .into_iter()
        .filter(|(_, status)| matches!(status, Status::Landed { .. }))
        .map(|(key, _)| key)
        .collect();
    ledger
        .facts()
        .iter()
        .filter(|fact| matches!(fact, Fact::ItemRoot(_)) && landed.contains(fact.item().key()))
        .map(|root| {
            let also = marked.get(root.item().key()).cloned().unwrap_or_default();
            let part = if also.is_empty() { 0.0 } else { 1.0 };
            Contribution {
                also,
                ..Contribution::one(root, Ok(part))
            }
        })
        .collect()
}
