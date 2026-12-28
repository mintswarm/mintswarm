//! The autonomy figures: the decision share, needed no correction, the question, answer and
//! assumption drill-downs, the leading signals and the factory share.
//!
//! Each is defined over the keys the catalogue has. A figure whose source the ledger holds no
//! fact of reads unknown, with the gap `never_recorded`, and a contribution whose fact lacks an
//! optional key the figure reads is unknown, with the gap `missing_key`.
//!
//! A run's asked questions are its blocking ones, Must decide and recommended:
//! `mintswarm.result.questions` less `mintswarm.result.assumptions`. A run with none is no
//! question round.

use std::collections::HashMap;

use mintswarm_domain::facts::catalogue::{
    ActorKind, DecisionKind, DecisionVerdict, Judge, PrAuthor, StageResult,
};
use mintswarm_domain::facts::ids::{FactId, ItemKey};
use mintswarm_domain::facts::{Fact, LogFact, kinds};

use super::figure::{Contribution, MISSING_KEY, Shape};
use super::rounds::landed;
use super::window::Attribution;
use super::{Definition, Ledger, decisions, landed_roots, scores, spelling, stage_runs};

/// Whether a decision had to be taken for the work to go on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    /// `mintswarm.decision.required` true.
    Required,
    /// `mintswarm.decision.required` false.
    Discretionary,
}

impl Policy {
    fn as_str(self) -> &'static str {
        match self {
            Policy::Required => "required",
            Policy::Discretionary => "discretionary",
        }
    }
}

/// `decision_share_<policy>`: the share of pipeline decisions a judge or a rule took, for
/// required or discretionary decisions.
///
/// - **Definition:** of the `decision_taken` facts whose `mintswarm.decision.required` matches
///   the policy, those whose `mintswarm.actor.kind` is `judge` or `rule`, over all of them.
///   Approvals, question rounds and round-cap stops each count once; assumptions confirmed in
///   an approval count with it, never apart. A decision by a `human`, `delegated` or `agent`
///   actor counts in the denominator only. The discretionary share is unknown while no
///   decision is recorded as not required.
/// - **Numerator:** the decisions taken by a judge or a rule.
/// - **Denominator:** the decisions of the policy.
/// - **Attribution:** each decision at the time it was taken.
/// - **Window:** decisions taken in the window, by item, stage or week.
/// - **Source facts:** `decision_taken` logs; recorded once the ledger holds any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecisionShare(pub Policy);

impl Definition for DecisionShare {
    fn name(&self) -> String {
        format!("decision_share_{}", self.0.as_str())
    }

    fn attribution(&self) -> Attribution {
        Attribution::Taken
    }

    fn shape(&self) -> Shape {
        Shape::Ratio
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        decisions(ledger).next().is_some()
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        let required = self.0 == Policy::Required;
        decisions(ledger)
            .filter(|(_, log)| log.attributes.decision.required == required)
            .map(|(fact, log)| {
                let judged = matches!(
                    log.attributes.actor.kind,
                    ActorKind::Judge | ActorKind::Rule
                );
                Contribution::one(fact, Ok(f64::from(u8::from(judged))))
            })
            .collect()
    }
}

/// `needed_no_correction`: the share of landed items no one had to correct.
///
/// - **Definition:** of the items landed, those with no `intervention` fact, over all of them.
///   An answered question round is a `decision_taken`, never an intervention, so it does not
///   count against an item.
/// - **Numerator:** the landed items with no intervention.
/// - **Denominator:** the landed items.
/// - **Attribution:** each item at its landing, its root's end.
/// - **Window:** items that landed in the window, by item, stage or week.
/// - **Source facts:** `item_root` spans and `intervention` logs; recorded once the ledger
///   holds any `intervention`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NeededNoCorrection;

impl Definition for NeededNoCorrection {
    fn name(&self) -> String {
        "needed_no_correction".to_owned()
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
            .any(|fact| matches!(fact, Fact::Intervention(_)))
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        landed(ledger, |fact| match fact {
            Fact::Intervention(log) => Some(log.item.key()),
            _ => None,
        })
        .into_iter()
        .map(|contribution| Contribution {
            numerator: contribution.numerator.map(|part| 1.0 - part),
            ..contribution
        })
        .collect()
    }
}

/// What a question figure counts of a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Count {
    /// The asked questions: Must decide and recommended.
    Questions,
    /// The Must decide questions.
    MustDecide,
}

impl Count {
    fn as_str(self) -> &'static str {
        match self {
            Count::Questions => "questions",
            Count::MustDecide => "must_decide",
        }
    }

    /// The count of `result`, or the gap that leaves it unknown.
    fn of(self, result: &StageResult) -> Result<f64, &'static str> {
        match self {
            Count::Questions => asked(result).map(f64::from),
            Count::MustDecide => result.must_decide.map(f64::from).ok_or(MISSING_KEY),
        }
    }
}

/// A run's asked questions, `questions` less `assumptions`, or `missing_key` when either key
/// is absent.
fn asked(result: &StageResult) -> Result<u32, &'static str> {
    match (result.questions, result.assumptions) {
        (Some(questions), Some(assumptions)) => Ok(questions.saturating_sub(assumptions)),
        _ => Err(MISSING_KEY),
    }
}

/// `questions_per_round`, `must_decide_per_round`: the questions a question round asked, or
/// its Must decide questions, per stage.
///
/// - **Definition:** the mean, over the stage runs that asked questions, of the run's asked
///   questions, `mintswarm.result.questions` less `mintswarm.result.assumptions`, or of its
///   `mintswarm.result.must_decide`. A run with only assumptions asked nothing and is no
///   question round. A run lacking either count, or the Must decide count for that figure, is
///   unknown, with the gap `missing_key`.
/// - **Numerator:** the sum of the runs' counts.
/// - **Denominator:** the question rounds.
/// - **Attribution:** each run at its end.
/// - **Window:** runs that ended in the window, split by item, stage or week and by the run's
///   stage.
/// - **Source facts:** `stage_run` spans; recorded once the ledger holds any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuestionsPerRound(pub Count);

impl Definition for QuestionsPerRound {
    fn name(&self) -> String {
        format!("{}_per_round", self.0.as_str())
    }

    fn attribution(&self) -> Attribution {
        Attribution::RunEnd
    }

    fn shape(&self) -> Shape {
        Shape::Ratio
    }

    fn per_stage(&self) -> bool {
        true
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        stage_runs(ledger).next().is_some()
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        stage_runs(ledger)
            .filter(|(_, run)| !matches!(asked(&run.attributes.result), Ok(0)))
            .map(|(fact, run)| {
                let numerator =
                    asked(&run.attributes.result).and_then(|_| self.0.of(&run.attributes.result));
                Contribution {
                    stage: Some(run.attributes.run.stage),
                    ..Contribution::one(fact, numerator)
                }
            })
            .collect()
    }
}

/// `questions_per_item`, `must_decide_per_item`: the questions asked of a landed item, or its
/// Must decide questions.
///
/// - **Definition:** the mean, over the landed items, of the sum over the item's stage runs of
///   the run's asked questions, `mintswarm.result.questions` less
///   `mintswarm.result.assumptions`, or of its `mintswarm.result.must_decide`; unknown, with
///   the gap `missing_key`, when one of the runs lacks a count it reads.
/// - **Numerator:** the sum over the items.
/// - **Denominator:** the landed items.
/// - **Attribution:** each item at its landing, its root's end.
/// - **Window:** items that landed in the window, by item, stage or week.
/// - **Source facts:** `item_root` and `stage_run` spans; recorded once the ledger holds any
///   `stage_run`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuestionsPerItem(pub Count);

impl Definition for QuestionsPerItem {
    fn name(&self) -> String {
        format!("{}_per_item", self.0.as_str())
    }

    fn attribution(&self) -> Attribution {
        Attribution::Landing
    }

    fn shape(&self) -> Shape {
        Shape::Ratio
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        stage_runs(ledger).next().is_some()
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        let mut by_item: HashMap<&ItemKey, Vec<&Fact>> = HashMap::new();
        for (fact, run) in stage_runs(ledger) {
            by_item.entry(run.item.key()).or_default().push(fact);
        }
        landed_roots(ledger)
            .into_iter()
            .map(|(root, _)| {
                let runs = by_item.remove(root.item().key()).unwrap_or_default();
                let numerator = runs.iter().try_fold(0.0, |sum, fact| match fact {
                    Fact::StageRun(run) => Ok(sum + self.0.of(&run.attributes.result)?),
                    _ => Ok(sum),
                });
                Contribution {
                    also: runs,
                    ..Contribution::one(root, numerator)
                }
            })
            .collect()
    }
}

/// How a question was answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnswerKind {
    /// The recommended option.
    Recommended,
    /// Another option.
    OtherOption,
    /// Free text.
    FreeText,
}

impl AnswerKind {
    fn as_str(self) -> &'static str {
        match self {
            AnswerKind::Recommended => "recommended",
            AnswerKind::OtherOption => "other_option",
            AnswerKind::FreeText => "free_text",
        }
    }

    /// The decision's answers of this kind, when recorded.
    fn of(self, decision: &kinds::DecisionTaken) -> Option<u32> {
        match self {
            AnswerKind::Recommended => decision.answers_recommended,
            AnswerKind::OtherOption => decision.answers_other_option,
            AnswerKind::FreeText => decision.answers_free_text,
        }
    }
}

/// The question-round decisions of `ledger`.
fn question_rounds(
    ledger: &Ledger,
) -> impl Iterator<Item = (&Fact, &LogFact<kinds::DecisionTaken>)> {
    decisions(ledger).filter(|(_, log)| log.attributes.decision.kind == DecisionKind::QuestionRound)
}

/// `answers_<kind>`: how many questions were answered with the recommended option, another
/// option or free text.
///
/// - **Definition:** the sum over `decision_taken` facts of kind `question_round` of
///   `mintswarm.decision.answers.<kind>`, for recommended, other option and free text; unknown,
///   with the gap `missing_key`, when a round lacks the key.
/// - **Numerator:** that sum; it is the value.
/// - **Denominator:** the question rounds summed.
/// - **Attribution:** each decision at the time it was taken.
/// - **Window:** decisions taken in the window, by item, stage or week.
/// - **Source facts:** `decision_taken` logs of kind `question_round`; recorded once the
///   ledger holds any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answers(pub AnswerKind);

impl Definition for Answers {
    fn name(&self) -> String {
        format!("answers_{}", self.0.as_str())
    }

    fn attribution(&self) -> Attribution {
        Attribution::Taken
    }

    fn shape(&self) -> Shape {
        Shape::Amount
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        question_rounds(ledger).next().is_some()
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        question_rounds(ledger)
            .map(|(fact, log)| {
                let count = self.0.of(&log.attributes).map(f64::from);
                Contribution::one(fact, count.ok_or(MISSING_KEY))
            })
            .collect()
    }
}

/// What an approval approves, for the assumption figures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subject {
    /// A plan: `plan_approval`.
    Plan,
    /// A PR: `landing_approval`.
    Pr,
}

impl Subject {
    fn as_str(self) -> &'static str {
        match self {
            Subject::Plan => "plan",
            Subject::Pr => "pr",
        }
    }

    fn kind(self) -> DecisionKind {
        match self {
            Subject::Plan => DecisionKind::PlanApproval,
            Subject::Pr => DecisionKind::LandingApproval,
        }
    }
}

/// What became of an assumption in an approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    /// The approver confirmed it.
    Confirmed,
    /// The approver overruled it.
    Overruled,
    /// The approval said nothing of it.
    Silent,
}

impl Fate {
    fn as_str(self) -> &'static str {
        match self {
            Fate::Confirmed => "confirmed",
            Fate::Overruled => "overruled",
            Fate::Silent => "silent",
        }
    }

    /// The decision's assumptions of this fate, when recorded.
    fn of(self, decision: &kinds::DecisionTaken) -> Option<u32> {
        match self {
            Fate::Confirmed => decision.assumptions_confirmed,
            Fate::Overruled => decision.assumptions_overruled,
            Fate::Silent => decision.assumptions_silent,
        }
    }
}

/// `assumptions_<subject>_<fate>`: the assumptions per approved plan or PR that were confirmed,
/// overruled or left silent.
///
/// - **Definition:** the mean, over the `decision_taken` facts of kind `plan_approval` (plan)
///   or `landing_approval` (PR) with verdict `approved`, of
///   `mintswarm.decision.assumptions.<fate>`, for confirmed, overruled and silent; unknown,
///   with the gap `missing_key`, when an approval lacks the key.
/// - **Numerator:** the sum of those counts.
/// - **Denominator:** the approvals.
/// - **Attribution:** each decision at the time it was taken.
/// - **Window:** decisions taken in the window, by item, stage or week.
/// - **Source facts:** `decision_taken` logs of the subject's kind with verdict `approved`;
///   recorded once the ledger holds any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Assumptions(pub Subject, pub Fate);

impl Assumptions {
    /// The approvals of the subject in `ledger`.
    fn approvals(
        self,
        ledger: &Ledger,
    ) -> impl Iterator<Item = (&Fact, &LogFact<kinds::DecisionTaken>)> {
        decisions(ledger).filter(move |(_, log)| {
            log.attributes.decision.kind == self.0.kind()
                && log.attributes.verdict == DecisionVerdict::Approved
        })
    }
}

impl Definition for Assumptions {
    fn name(&self) -> String {
        format!("assumptions_{}_{}", self.0.as_str(), self.1.as_str())
    }

    fn attribution(&self) -> Attribution {
        Attribution::Taken
    }

    fn shape(&self) -> Shape {
        Shape::Ratio
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        self.approvals(ledger).next().is_some()
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        self.approvals(ledger)
            .map(|(fact, log)| {
                let count = self.1.of(&log.attributes).map(f64::from);
                Contribution::one(fact, count.ok_or(MISSING_KEY))
            })
            .collect()
    }
}

/// The decision kind a judge's verdict stands in for.
pub(crate) fn approval_of(judge: Judge) -> DecisionKind {
    match judge {
        Judge::Plan => DecisionKind::PlanApproval,
        Judge::Landing => DecisionKind::LandingApproval,
        Judge::Decomposition => DecisionKind::DecompositionApproval,
    }
}

/// Whether the judge would approve on `score`: at or above its threshold, with no hard trigger.
fn would_approve(score: &kinds::ConfidenceScored) -> bool {
    score.value >= score.threshold && score.hard_triggers.as_ref().is_none_or(Vec::is_empty)
}

/// `shadow_agreement_<judge>`: the share of human decisions the judge's shadow confidence
/// agreed with.
///
/// - **Definition:** of the `decision_taken` facts by a `human` actor, of the judge's approval
///   kind (`plan_approval`, `landing_approval` or `decomposition_approval`), whose
///   `mintswarm.decision.confidence_fact` names a `confidence_scored` of the judge in the
///   ledger, those the judge agreed with, over all of them. The judge would approve when the
///   score's value is at or above its threshold and no hard trigger fired; it agrees when it
///   would approve and the verdict is `approved`, or when neither holds. A decision without a
///   resolvable link is left out.
/// - **Numerator:** the decisions the judge agreed with.
/// - **Denominator:** the linked human decisions.
/// - **Attribution:** each decision at the time it was taken.
/// - **Window:** decisions taken in the window, by item, stage or week.
/// - **Source facts:** `decision_taken` and `confidence_scored` logs; recorded once the
///   ledger holds any `confidence_scored`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShadowAgreement(pub Judge);

impl Definition for ShadowAgreement {
    fn name(&self) -> String {
        format!("shadow_agreement_{}", spelling(&self.0))
    }

    fn attribution(&self) -> Attribution {
        Attribution::Taken
    }

    fn shape(&self) -> Shape {
        Shape::Ratio
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        scores(ledger).next().is_some()
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        let scored: HashMap<FactId, (&Fact, &LogFact<kinds::ConfidenceScored>)> = scores(ledger)
            .filter(|(_, log)| log.attributes.judge == self.0)
            .filter_map(|(fact, log)| Some((fact.fact_id()?, (fact, log))))
            .collect();
        decisions(ledger)
            .filter(|(_, log)| {
                log.attributes.actor.kind == ActorKind::Human
                    && log.attributes.decision.kind == approval_of(self.0)
            })
            .filter_map(|(fact, log)| {
                let (score_fact, score) = scored.get(log.attributes.confidence_fact.as_ref()?)?;
                let approved = log.attributes.verdict == DecisionVerdict::Approved;
                let agreed = would_approve(&score.attributes) == approved;
                Some(Contribution {
                    also: vec![*score_fact],
                    ..Contribution::one(fact, Ok(f64::from(u8::from(agreed))))
                })
            })
            .collect()
    }
}

/// `recommendation_taken`: the share of answers that took the recommended option.
///
/// - **Definition:** over the `decision_taken` facts of kind `question_round`, the answers
///   `mintswarm.decision.answers.recommended` over all answers, the sum of the recommended,
///   other option and free text counts; unknown, with the gap `missing_key`, when a round
///   lacks one of the three counts.
/// - **Numerator:** the answers that took the recommendation.
/// - **Denominator:** all answers.
/// - **Attribution:** each decision at the time it was taken.
/// - **Window:** decisions taken in the window, by item, stage or week.
/// - **Source facts:** `decision_taken` logs of kind `question_round`; recorded once the
///   ledger holds any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecommendationTaken;

impl Definition for RecommendationTaken {
    fn name(&self) -> String {
        "recommendation_taken".to_owned()
    }

    fn attribution(&self) -> Attribution {
        Attribution::Taken
    }

    fn shape(&self) -> Shape {
        Shape::Ratio
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        question_rounds(ledger).next().is_some()
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        question_rounds(ledger)
            .map(|(fact, log)| {
                let counts = [
                    AnswerKind::Recommended,
                    AnswerKind::OtherOption,
                    AnswerKind::FreeText,
                ]
                .map(|kind| kind.of(&log.attributes));
                match counts {
                    [Some(recommended), Some(other), Some(free)] => Contribution {
                        denominator: f64::from(recommended + other + free),
                        ..Contribution::one(fact, Ok(f64::from(recommended)))
                    },
                    _ => Contribution {
                        denominator: 0.0,
                        ..Contribution::one(fact, Err(MISSING_KEY))
                    },
                }
            })
            .collect()
    }
}

/// `factory_share`: the share of merged PRs the factory wrote.
///
/// - **Definition:** the `pr_merged` facts whose `mintswarm.pr.authored_by` is `factory`, over
///   all `pr_merged` facts.
/// - **Numerator:** the merged PRs the factory authored.
/// - **Denominator:** the merged PRs.
/// - **Attribution:** each PR at its merge.
/// - **Window:** PRs merged in the window, by item, stage or week.
/// - **Source facts:** `pr_merged` logs; recorded once the ledger holds any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FactoryShare;

impl Definition for FactoryShare {
    fn name(&self) -> String {
        "factory_share".to_owned()
    }

    fn attribution(&self) -> Attribution {
        Attribution::Merge
    }

    fn shape(&self) -> Shape {
        Shape::Ratio
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        ledger
            .facts()
            .iter()
            .any(|fact| matches!(fact, Fact::PrMerged(_)))
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        ledger
            .facts()
            .iter()
            .filter_map(|fact| match fact {
                Fact::PrMerged(log) => {
                    let factory = log.attributes.pr.authored_by == PrAuthor::Factory;
                    Some(Contribution::one(fact, Ok(f64::from(u8::from(factory)))))
                }
                _ => None,
            })
            .collect()
    }
}
