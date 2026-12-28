//! The confidence figures: each judge's scores by band, the share at or above its threshold,
//! how often each hard trigger fired, and calibration pairs of confidence against what
//! followed.
//!
//! Every figure is attributed at the score's time and recorded once the ledger holds any
//! `confidence_scored`. A band is named as the catalogue spells it with `-` written `_`, so
//! `likely-safe` is `likely_safe`. Hard triggers and calibration pairs are split by name: one
//! row per trigger name, or per band and outcome, that the ledger holds for the judge.

use std::collections::BTreeSet;

use mintswarm_domain::facts::catalogue::{Band, Judge};
use mintswarm_domain::facts::{Fact, LogFact, kinds};

use super::autonomy::approval_of;
use super::figure::{Contribution, Shape};
use super::window::Attribution;
use super::{Definition, Ledger, decisions, scores, spelling};

/// A band's part of a figure name: its catalogue spelling with `-` written `_`.
fn band_name(band: Band) -> String {
    spelling(&band).replace('-', "_")
}

/// The scores of `judge` in `ledger`.
fn of_judge(
    ledger: &Ledger,
    judge: Judge,
) -> impl Iterator<Item = (&Fact, &LogFact<kinds::ConfidenceScored>)> {
    scores(ledger).filter(move |(_, log)| log.attributes.judge == judge)
}

/// Whether `ledger` holds any `confidence_scored`.
fn any_score(ledger: &Ledger) -> bool {
    scores(ledger).next().is_some()
}

/// `confidence_band_<judge>_<band>`: the share of a judge's scores in one band.
///
/// - **Definition:** of the `confidence_scored` facts of the judge (plan, landing or
///   decomposition), those whose `mintswarm.confidence.band` is the band (safe, likely safe,
///   needs review, uncertain or blocked), over all of them; the five bands of a judge sum to 1.
/// - **Numerator:** the judge's scores in the band.
/// - **Denominator:** the judge's scores.
/// - **Attribution:** each score at the time it was scored.
/// - **Window:** scores given in the window, by item, stage or week.
/// - **Source facts:** `confidence_scored` logs; recorded once the ledger holds any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfidenceBand(pub Judge, pub Band);

impl Definition for ConfidenceBand {
    fn name(&self) -> String {
        format!(
            "confidence_band_{}_{}",
            spelling(&self.0),
            band_name(self.1)
        )
    }

    fn attribution(&self) -> Attribution {
        Attribution::Scored
    }

    fn shape(&self) -> Shape {
        Shape::Ratio
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        any_score(ledger)
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        of_judge(ledger, self.0)
            .map(|(fact, log)| {
                let within = log.attributes.band == self.1;
                Contribution::one(fact, Ok(f64::from(u8::from(within))))
            })
            .collect()
    }
}

/// `confidence_over_threshold_<judge>`: the share of a judge's scores at or above its
/// threshold.
///
/// - **Definition:** of the `confidence_scored` facts of the judge, those whose
///   `mintswarm.confidence.value` is at or above their own `mintswarm.confidence.threshold`,
///   over all of them.
/// - **Numerator:** the judge's scores at or above the threshold.
/// - **Denominator:** the judge's scores.
/// - **Attribution:** each score at the time it was scored.
/// - **Window:** scores given in the window, by item, stage or week.
/// - **Source facts:** `confidence_scored` logs; recorded once the ledger holds any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverThreshold(pub Judge);

impl Definition for OverThreshold {
    fn name(&self) -> String {
        format!("confidence_over_threshold_{}", spelling(&self.0))
    }

    fn attribution(&self) -> Attribution {
        Attribution::Scored
    }

    fn shape(&self) -> Shape {
        Shape::Ratio
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        any_score(ledger)
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        of_judge(ledger, self.0)
            .map(|(fact, log)| {
                let over = log.attributes.value >= log.attributes.threshold;
                Contribution::one(fact, Ok(f64::from(u8::from(over))))
            })
            .collect()
    }
}

/// `hard_triggers_<judge>_<trigger>`: the share of a judge's scores that fired one hard
/// trigger, split by the trigger's name.
///
/// - **Definition:** for each trigger name some `confidence_scored` of the judge holds in
///   `mintswarm.confidence.hard_triggers`, the judge's scores holding it over all the judge's
///   scores. A judge none of whose scores fired a trigger has no row.
/// - **Numerator:** the judge's scores that fired the trigger.
/// - **Denominator:** the judge's scores.
/// - **Attribution:** each score at the time it was scored.
/// - **Window:** scores given in the window, by item, stage or week, and by trigger name.
/// - **Source facts:** `confidence_scored` logs; recorded once the ledger holds any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HardTriggers(pub Judge);

impl Definition for HardTriggers {
    fn name(&self) -> String {
        format!("hard_triggers_{}", spelling(&self.0))
    }

    fn attribution(&self) -> Attribution {
        Attribution::Scored
    }

    fn shape(&self) -> Shape {
        Shape::Ratio
    }

    fn per_name(&self) -> bool {
        true
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        any_score(ledger)
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        let names: BTreeSet<&str> = of_judge(ledger, self.0)
            .flat_map(|(_, log)| log.attributes.hard_triggers.iter().flatten())
            .map(String::as_str)
            .collect();
        of_judge(ledger, self.0)
            .flat_map(|(fact, log)| {
                let fired = log.attributes.hard_triggers.as_deref().unwrap_or_default();
                names.iter().map(move |name| {
                    let holds = fired.iter().any(|t| t == name);
                    Contribution {
                        split: Some((*name).to_owned()),
                        ..Contribution::one(fact, Ok(f64::from(u8::from(holds))))
                    }
                })
            })
            .collect()
    }
}

/// `calibration_pairs_<judge>_<band>_<outcome>`: how many of a judge's scores in a band were
/// followed by an outcome, split by band and outcome.
///
/// - **Definition:** the count of pairs of a `confidence_scored` of the judge with what
///   followed it. The pair's decision is the `decision_taken` whose
///   `mintswarm.decision.confidence_fact` names the score; without one, the item's next
///   `decision_taken` of the judge's approval kind (`plan_approval`, `landing_approval` or
///   `decomposition_approval`) at or after the score's time. Its outcome is the decision's
///   verdict as the catalogue spells it, such as `approved` or `changes_requested`. A paired
///   score whose item has a `pr_reverted` after the decision gives one more pair, of outcome
///   `reverted`. A score with no such decision gives no pair.
/// - **Numerator:** that count; it is the value.
/// - **Denominator:** the same pairs.
/// - **Attribution:** each pair at the time its score was scored.
/// - **Window:** scores given in the window, by item, stage or week, and by band and outcome.
/// - **Source facts:** `confidence_scored`, `decision_taken` and `pr_reverted` logs; recorded
///   once the ledger holds any `confidence_scored`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalibrationPairs(pub Judge);

impl Definition for CalibrationPairs {
    fn name(&self) -> String {
        format!("calibration_pairs_{}", spelling(&self.0))
    }

    fn attribution(&self) -> Attribution {
        Attribution::Scored
    }

    fn shape(&self) -> Shape {
        Shape::Amount
    }

    fn per_name(&self) -> bool {
        true
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        any_score(ledger)
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        let kind = approval_of(self.0);
        let mut out = Vec::new();
        for (fact, score) in of_judge(ledger, self.0) {
            let id = fact.fact_id();
            let linked = decisions(ledger).find(|(_, log)| {
                log.attributes.confidence_fact.is_some() && log.attributes.confidence_fact == id
            });
            let next = || {
                decisions(ledger)
                    .filter(|(_, log)| {
                        log.item.key() == score.item.key()
                            && log.attributes.decision.kind == kind
                            && log.time >= score.time
                    })
                    .min_by_key(|(_, log)| log.time)
            };
            let Some((decision, taken)) = linked.or_else(next) else {
                continue;
            };
            let band = band_name(score.attributes.band);
            out.push(Contribution {
                split: Some(format!("{band}_{}", spelling(&taken.attributes.verdict))),
                also: vec![decision],
                ..Contribution::one(fact, Ok(1.0))
            });
            let revert = ledger.facts().iter().find(|other| match other {
                Fact::PrReverted(log) => {
                    log.item.key() == score.item.key() && log.time > taken.time
                }
                _ => false,
            });
            if let Some(revert) = revert {
                out.push(Contribution {
                    split: Some(format!("{band}_reverted")),
                    also: vec![decision, revert],
                    ..Contribution::one(fact, Ok(1.0))
                });
            }
        }
        out
    }
}
