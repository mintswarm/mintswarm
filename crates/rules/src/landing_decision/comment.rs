//! The PR comment the landing decision prints in every mode that runs: `comment` in
//! `.mintswarm/dogfood/landing/decision.py`, with its heading per mode.
//!
//! Model, facts and session text goes through [`span`], so no line of the comment quotes an input
//! file or can be a steer marker; the unusable rows carry only the fixed problem strings.

use mintswarm_domain::records::{
    AgentEntry, LandingDecisionRecord, LandingFloorLayer, LayerStatus, Mode, Verdict,
};

use super::{UNCHANGED, decision_name, floor_verdict, hit_rules, unsettled_steers};
use crate::landing_floor::RULES;
use crate::landing_judgement::{AUTHORITY_TRIGGERS, steer_check};
use crate::render::comment::judgement_rows;
use crate::render::span;

/// The heading under `shadow`.
pub const SHADOW_HEADING: &str = "### Shadow record: landing";

/// The heading under `judged` and `dangerously-auto`.
pub const HEADING: &str = "### Landing decision";

/// `maybe`: a known value as a [`span`], else `not known`.
fn maybe(value: Option<&str>) -> String {
    value.map_or_else(|| "not known".to_owned(), span)
}

/// The floor rows: `floor_rows`.
fn floor_rows(layer: &LandingFloorLayer) -> Vec<String> {
    let mut rows = match floor_verdict(layer) {
        // fixed strings from the decision
        None => {
            return vec![format!(
                "- **Floor:** unusable: {}",
                layer.problems.join("; ")
            )];
        }
        Some(Verdict::Clean) => vec![format!(
            "- **Floor:** clean, {} of {} rules",
            layer.rules.len(),
            RULES.len()
        )],
        Some(Verdict::Hit) => {
            let names: Vec<String> = hit_rules(layer).map(|r| format!("`{}`", r.rule)).collect();
            let mut rows = vec![format!("- **Floor:** hit on {}", names.join(", "))];
            for rule in hit_rules(layer) {
                let reasons: Vec<String> = rule.reasons.iter().map(|r| span(r)).collect();
                rows.push(format!(
                    "- **Floor hit `{}`:** {}",
                    rule.rule,
                    reasons.join("; ")
                ));
            }
            rows
        }
    };
    if !layer.evidence.is_empty() {
        let evidence: Vec<String> = layer.evidence.iter().map(|e| span(e)).collect();
        rows.push(format!("- **Floor evidence:** {}", evidence.join("; ")));
    }
    if !layer.not_evaluated.is_empty() {
        let names: Vec<String> = layer
            .not_evaluated
            .iter()
            .map(|name| format!("`{name}`"))
            .collect();
        rows.push(format!("- **Not evaluated:** {}", names.join(", ")));
    }
    rows
}

/// The judgement rows of the plan decision with the landing authority triggers, or one row
/// saying no landing stage ran.
fn judgement_part(record: &LandingDecisionRecord) -> Vec<String> {
    let judged = &record.layers.judgement;
    if judged.status == LayerStatus::NotRun {
        return vec![format!(
            "- **Judgement:** not run: mode `{}` runs no landing stage and decides on the floor.",
            record.mode.name()
        )];
    }
    let suffix = if judged.status == LayerStatus::Unusable {
        format!(": {}", judged.problems.join("; "))
    } else {
        String::new()
    };
    judgement_rows(
        judged.into(),
        record.min_confidence,
        &suffix,
        &AUTHORITY_TRIGGERS,
    )
}

/// One row per steer verdict, and one per reason the steers are not settled.
fn steer_rows(record: &LandingDecisionRecord) -> Vec<String> {
    let (floor, judged) = (&record.layers.floor, &record.layers.judgement);
    let steers = &record.inputs.steers;
    let mut rows: Vec<String> = judged
        .steer_verdicts
        .iter()
        .map(|verdict| {
            format!(
                "- **Steer verdict `{}`:** {}: {}",
                verdict.result.name(),
                span(&verdict.steer),
                span(&verdict.evidence)
            )
        })
        .collect();
    let unsettled = steer_check(floor, judged, steers).unsettled;
    rows.extend(
        unsettled_steers(judged, steers, unsettled)
            .iter()
            .map(|reason| format!("- **Steer not settled:** {}", span(reason))),
    );
    rows
}

/// `agent_row`: the harness, the model that ran (with the configured one after it when they
/// differ) and the effort.
fn agent_row(entry: &AgentEntry) -> String {
    let mut model = maybe(entry.model.as_deref());
    if entry.model_differs {
        model.push_str(&format!(
            " (configured {})",
            maybe(entry.configured_model.as_deref())
        ));
    }
    format!(
        "{} {model} {}",
        maybe(entry.harness.as_deref()),
        maybe(entry.effort.as_deref())
    )
}

/// The PR comment for `record`: `comment`.
pub fn comment(record: &LandingDecisionRecord) -> String {
    let subject = &record.subject;
    let approval = &record.inputs.approval;
    let heading = if record.mode == Mode::Shadow {
        SHADOW_HEADING
    } else {
        HEADING
    };
    let agents = [
        ("implement", &record.agents.implement),
        ("review", &record.agents.review),
        ("landing", &record.agents.landing),
    ]
    .iter()
    .map(|(stage, entry)| format!("{stage} {}", agent_row(entry)))
    .collect::<Vec<_>>()
    .join("; ");
    let mut lines = vec![
        heading.to_owned(),
        String::new(),
        format!("Mode `{}`. {UNCHANGED}", record.mode.name()),
        String::new(),
        format!(
            "- **PR:** #{}, head commit `{}`, base commit `{}`",
            subject.pr.0, subject.head.commit.0, subject.base.commit.0
        ),
    ];
    lines.extend(floor_rows(&record.layers.floor));
    lines.extend(judgement_part(record));
    lines.extend(steer_rows(record));
    lines.push(format!(
        "- **Would-be decision:** `{}`",
        decision_name(record.would_be)
    ));
    lines.push(format!(
        "- **Effective decision:** `{}`",
        decision_name(record.effective)
    ));
    lines.push(format!(
        "- **Plan approval (input):** approver {}, \
         approved at {}",
        maybe(approval.approver.as_deref()),
        maybe(approval.approved_at.as_deref())
    ));
    lines.push(format!("- **Agents (harness, model, effort):** {agents}"));
    lines.join("\n") + "\n"
}
