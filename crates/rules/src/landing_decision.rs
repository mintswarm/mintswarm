//! The landing decision over its read inputs: the pure part of
//! `.mintswarm/dogfood/landing/decision.py`.
//!
//! [`decide`] takes the base config's bytes, the plan, the resolved refs and their merge base,
//! the PR number, and the facts, the landing floor's verdict and the landing document as
//! [`Input`] values. It holds the verdict to its bindings without recomputing the floor, reads the
//! landing document with [`landing_judgement::judgement`], applies the landing mode, and gives
//! the `landing.json` record, its text, the outcome and the comment `decision.py` prints. It
//! reads and writes nothing itself.
//!
//! - [`verdict`]: the facts check and the floor layer;
//! - [`comment`]: the PR comment, with its heading per mode.
//!
//! The mode and the threshold are `pipeline.landing`'s, never the plan approval's. A missing or
//! mismatched verdict, facts file or landing document is not unusable input: it makes that layer
//! unusable. The problem, reason and comment strings are `decision.py`'s, verbatim.

pub mod comment;
pub mod verdict;

use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::records::{
    AgentEntry, BaseRef, ConfigRef, Decision, FactsInput, Json, JudgedSteer, LandingAgents,
    LandingDecisionRecord, LandingFloorLayer, LandingInputs, LandingJudgementLayer, LandingLayers,
    LandingSubject, LayerStatus, Mode, Verdict as RuleVerdict,
};
use serde_json::Value;

use crate::binding::{bind, digest};
use crate::exit::{Outcome, Unusable, Verdict};
use crate::json::{self, Style};
use crate::landing_floor::{Item, RULES};
use crate::landing_judgement::{self, AUTHORITY_TRIGGERS, LandingJudgement};
use crate::plan_decision::envelope::BANDS;
use crate::plan_floor::config;

pub use crate::plan_decision::Input;

/// The stage the judgement layer names.
pub const STAGE: &str = "landing";

/// Why the decision refuses a config whose landing mode is `human`.
pub const HUMAN_REFUSED: &str = "mode human: the landing decision does not run";

/// Why the decision refuses a landing document under `dangerously-auto`.
pub const LANDING_REFUSED: &str =
    "mode dangerously-auto runs no landing stage: --landing and --landing-model are refused";

/// The comment's line on what the decision changes.
pub const UNCHANGED: &str = "This decision changes nothing: the maintainer approves this PR and the bot merges it as before.";

/// Why the decision refuses to run without a landing document under `mode`, `shadow` or
/// `judged`.
pub fn landing_required(mode: Mode) -> String {
    format!(
        "missing --landing: mode {} runs the landing stage",
        mode.name()
    )
}

/// The landing stage's document, and the model it ran on when the caller states it.
#[derive(Clone, Copy, Debug)]
pub struct LandingDocument<'a> {
    /// The document's path, as the record names it.
    pub path: &'a str,
    /// The document.
    pub input: Input<'a>,
    /// The model the landing stage ran on, when stated.
    pub model: Option<&'a str>,
}

/// What the landing decision reads.
#[derive(Clone, Copy, Debug)]
pub struct Inputs<'a> {
    /// The repository config's source document at the base commit, at its own path, which the
    /// record names and the floor verdict must name.
    pub config: &'a Item,
    /// The issue's components, in the issue's order.
    pub components: &'a [String],
    /// The approved plan's path, as the record names it.
    pub plan_path: &'a str,
    /// The approved plan.
    pub plan: &'a [u8],
    /// The base ref as given and the commit it resolves to.
    pub base: &'a BaseRef,
    /// The head ref as given and the commit it resolves to.
    pub head: &'a BaseRef,
    /// The merge base of the two commits, `None` when there is none.
    pub merge_base: Option<&'a RevId>,
    /// The PR's number.
    pub pr: u64,
    /// The facts file's path, as the record names it.
    pub facts_path: &'a str,
    /// The landing facts.
    pub facts: Input<'a>,
    /// `.mintswarm/job/outputs/landing-floor.json`.
    pub verdict: Input<'a>,
    /// The landing document: required under `shadow` and `judged`, refused under
    /// `dangerously-auto`, which runs no landing stage.
    pub landing: Option<LandingDocument<'a>>,
}

/// The decision reached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decided {
    record: LandingDecisionRecord,
    text: String,
    comment: String,
    warnings: Vec<String>,
}

impl Decided {
    /// The record, as `landing.json` holds it.
    pub fn record(&self) -> &LandingDecisionRecord {
        &self.record
    }

    /// The text of `landing.json`, as
    /// `json.dumps(record, indent=2, ensure_ascii=False) + "\n"` writes it.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The PR comment `decision.py` prints in every mode that runs.
    pub fn comment(&self) -> &str {
        &self.comment
    }

    /// The config's warnings, `RepoConfig::warnings`: one for each mode set to
    /// `dangerously-auto`.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The outcome: [`Verdict::Clean`] (exit 0) when `effective` is `auto`, [`Verdict::Hit`]
    /// (exit 1) when it is `human`.
    pub fn outcome(&self) -> Outcome {
        Ok(match self.record.effective {
            Decision::Auto => Verdict::Clean,
            Decision::Human => Verdict::Hit,
        })
    }
}

/// The mode's rule, the first reason: `MODE_REASONS`.
fn mode_reason(mode: Mode) -> &'static str {
    match mode {
        Mode::Human => HUMAN_REFUSED,
        Mode::Shadow => {
            "mode shadow: every change goes to a human; would_be is recorded for comparison and \
             changes nothing"
        }
        Mode::Judged => "mode judged: effective is would_be; nothing merges on effective yet",
        Mode::DangerouslyAuto => {
            "mode dangerously-auto: no landing stage runs and effective is auto exactly on a \
             clean floor; nothing merges on effective yet"
        }
    }
}

pub(crate) fn decision_name(decision: Decision) -> &'static str {
    match decision {
        Decision::Auto => "auto",
        Decision::Human => "human",
    }
}

/// The floor's result: its verdict when usable, else `None`.
pub(crate) fn floor_verdict(layer: &LandingFloorLayer) -> Option<RuleVerdict> {
    if layer.status == LayerStatus::Usable {
        layer.verdict
    } else {
        None
    }
}

/// The hit rules of a floor layer.
pub(crate) fn hit_rules(
    layer: &LandingFloorLayer,
) -> impl Iterator<Item = &mintswarm_domain::records::RuleResult> {
    layer
        .rules
        .iter()
        .filter(|rule| rule.result == RuleVerdict::Hit)
}

/// The judgement layer under `dangerously-auto`, which runs no landing stage: `not_run_layer`.
fn not_run_layer() -> LandingJudgementLayer {
    LandingJudgementLayer {
        status: LayerStatus::NotRun,
        problems: Vec::new(),
        stage: STAGE.to_owned(),
        path: String::new(),
        sha256: None,
        confidence: None,
        band: None,
        hard_triggers: Vec::new(),
        doubts: Vec::new(),
        reasons: Vec::new(),
        safety_verdicts: Vec::new(),
        steer_verdicts: Vec::new(),
    }
}

/// The judgement layer for the landing document: `judgement_layer`.
fn judgement_layer(document: &LandingDocument<'_>) -> LandingJudgementLayer {
    let mut layer = LandingJudgementLayer {
        status: LayerStatus::Unusable,
        problems: Vec::new(),
        stage: STAGE.to_owned(),
        path: document.path.to_owned(),
        ..not_run_layer()
    };
    let bytes = match document.input {
        Input::Missing => {
            layer.problems = vec!["the landing document is missing".to_owned()];
            return layer;
        }
        Input::Unreadable => {
            layer.problems = vec!["the landing document cannot be read".to_owned()];
            return layer;
        }
        Input::Bytes(bytes) => bytes,
    };
    layer.sha256 = Some(digest(bytes));
    let judged = landing_judgement::judgement(bytes);
    let safety_verdicts = if judged.status == LayerStatus::Usable {
        landing_judgement::safety_verdicts(bytes)
    } else {
        Vec::new()
    };
    LandingJudgementLayer {
        status: judged.status,
        problems: judged.problems,
        confidence: judged.confidence,
        band: judged.band,
        hard_triggers: judged.hard_triggers,
        doubts: judged.doubts,
        reasons: judged.reasons,
        safety_verdicts,
        steer_verdicts: landing_judgement::steer_verdicts(bytes),
        ..layer
    }
}

/// The layer's fields that [`landing_judgement::judged_decision`] reads.
fn judgement_of(layer: &LandingJudgementLayer) -> LandingJudgement {
    LandingJudgement {
        status: layer.status,
        problems: layer.problems.clone(),
        confidence: layer.confidence,
        band: layer.band,
        hard_triggers: layer.hard_triggers.clone(),
        doubts: layer.doubts.clone(),
        reasons: layer.reasons.clone(),
    }
}

/// The `unsettled` reasons of a steer check to show: none when there is neither a recorded steer
/// nor a steer verdict, since the floor's hit then says it all.
pub(crate) fn unsettled_steers(
    judged: &LandingJudgementLayer,
    steers: &[JudgedSteer],
    unsettled: Vec<String>,
) -> Vec<String> {
    if judged.steer_verdicts.is_empty() && steers.is_empty() {
        return Vec::new();
    }
    unsettled
}

/// `would_be`, `effective` and the reasons, as `decide` gives them.
fn judge(
    mode: Mode,
    min_confidence: u64,
    floor: &LandingFloorLayer,
    judged: &LandingJudgementLayer,
    steers: &[JudgedSteer],
) -> (Decision, Decision, Vec<String>) {
    let verdict = floor_verdict(floor);
    let check = landing_judgement::steer_check(floor, judged, steers);
    // A hit whose steers all have a followed verdict counts as clean; a steer that is not settled
    // counts as a hit even on a clean floor.
    let counted = verdict.map(|_| {
        if check.open_hits.is_empty() && check.unsettled.is_empty() {
            RuleVerdict::Clean
        } else {
            RuleVerdict::Hit
        }
    });
    let not_run = judged.status == LayerStatus::NotRun;
    let would_be = if not_run {
        // With no judgement, the floor is the only layer, so its decision is the would-be one.
        if counted == Some(RuleVerdict::Clean) {
            Decision::Auto
        } else {
            Decision::Human
        }
    } else {
        landing_judgement::judged_decision(counted, &judgement_of(judged), min_confidence)
    };
    let effective = match mode {
        Mode::Judged | Mode::DangerouslyAuto => would_be,
        Mode::Human | Mode::Shadow => Decision::Human,
    };
    let mut reasons = vec![mode_reason(mode).to_owned()];
    match verdict {
        Some(RuleVerdict::Clean) => reasons.push(format!(
            "floor: clean, {} of {} rules",
            floor.rules.len(),
            RULES.len()
        )),
        Some(RuleVerdict::Hit) => {
            let names: Vec<&str> = hit_rules(floor).map(|r| r.rule.as_str()).collect();
            reasons.push(format!("floor: hit on {}", names.join(", ")));
            for rule in hit_rules(floor) {
                reasons.push(format!(
                    "floor hit {}: {}",
                    rule.rule,
                    rule.reasons.join("; ")
                ));
            }
        }
        None => {
            reasons.push("floor: unusable".to_owned());
            reasons.extend(floor.problems.iter().map(|p| format!("floor: {p}")));
        }
    }
    reasons.extend(
        floor
            .evidence
            .iter()
            .map(|e| format!("floor evidence: {e}")),
    );
    if not_run {
        reasons.push("judgement: not run".to_owned());
    } else if judged.status == LayerStatus::Usable {
        let band = judged.band.map_or("", |band| {
            BANDS.iter().find(|b| b.1 == band).map_or("", |b| b.0)
        });
        let confidence = judged.confidence.unwrap_or(0);
        let reason = judged.reasons.first().map_or("", String::as_str);
        reasons.push(format!("judgement: {band} {confidence}: {reason}"));
        let (authority, unusable): (Vec<&str>, Vec<&str>) = judged
            .hard_triggers
            .iter()
            .map(String::as_str)
            .partition(|t| AUTHORITY_TRIGGERS.contains(t));
        reasons.extend(
            unusable
                .iter()
                .map(|t| format!("judgement: hard trigger {t}")),
        );
        if !authority.is_empty() {
            reasons.push(format!(
                "judgement: requires the maintainer: {}",
                authority.join(", ")
            ));
        }
        if judged.hard_triggers.is_empty() && u64::from(confidence) < min_confidence {
            reasons.push(format!(
                "judgement: confidence {confidence} below min_confidence {min_confidence}"
            ));
        }
    } else {
        reasons.push("judgement: unusable".to_owned());
        reasons.extend(judged.problems.iter().map(|p| format!("judgement: {p}")));
    }
    for verdict in &judged.steer_verdicts {
        reasons.push(format!(
            "steer verdict: {} on {}: {}",
            verdict.result.name(),
            verdict.steer,
            verdict.evidence
        ));
    }
    reasons.extend(
        unsettled_steers(judged, steers, check.unsettled)
            .into_iter()
            .map(|reason| format!("steers: {reason}")),
    );
    reasons.push(format!("would_be: {}", decision_name(would_be)));
    reasons.push(format!("effective: {}", decision_name(effective)));
    (would_be, effective, reasons)
}

/// An object `value`, or none.
fn mapping(value: Option<&Value>) -> Option<&Value> {
    value.filter(|v| v.is_object())
}

/// The agents of implement, review and landing: `pipeline.<stage>.agent` over `pipeline.agent`
/// in the base config `value`, with the landing `model` that ran when it is stated: `agents`.
///
/// For each of the harness, the model and the effort, the stage's key wins when it is present,
/// else the default's; a value that is absent or not a string is `None`, and a section that is
/// not a mapping counts as an empty one.
fn agents(value: &Value, model: Option<&str>) -> LandingAgents {
    let pipeline = mapping(value.get("pipeline"));
    let default = mapping(pipeline.and_then(|p| p.get("agent")));
    let entry = |stage: &str, stated: Option<&str>| {
        let own =
            mapping(mapping(pipeline.and_then(|p| p.get(stage))).and_then(|s| s.get("agent")));
        let pick = |key: &str| {
            let value = match own.and_then(|o| o.get(key)) {
                Some(value) => Some(value),
                None => default.and_then(|d| d.get(key)),
            };
            value.and_then(Value::as_str).map(str::to_owned)
        };
        let configured = pick("model");
        let given = stated.is_some();
        let model = stated.map_or_else(|| configured.clone(), |m| Some(m.to_owned()));
        AgentEntry {
            harness: pick("harness"),
            model_differs: given && model != configured,
            model,
            effort: pick("effort"),
            configured_model: configured,
            model_given: given,
        }
    };
    LandingAgents {
        implement: entry("implement", None),
        review: entry("review", None),
        landing: entry(STAGE, model),
    }
}

/// The facts' issue: an integer that fits, never a bool.
fn issue_of(facts: Option<&Json>) -> Option<IssueNumber> {
    match facts.and_then(|facts| crate::plan_decision::verdict::get(facts, "issue")) {
        Some(Json::Int(i)) => u64::try_from(*i).ok().map(IssueNumber),
        Some(Json::UInt(u)) => Some(IssueNumber(*u)),
        _ => None,
    }
}

/// The decision `decision.py` reaches on `inputs`, or why they cannot be used.
///
/// Unusable input, checked in this order: a config that does not load or does not define the
/// components ([`config::view_of`]), a plan that is not UTF-8, landing mode `human`, a landing
/// document under `dangerously-auto` or none under `shadow` or `judged`, and a landing
/// `min_confidence` that does not fit the record. A missing or mismatched verdict, facts file or
/// landing document makes that layer unusable instead.
///
/// A floor hit on the steers alone counts as clean when [`landing_judgement::steer_check`] finds
/// every steer settled, and a steer that is not settled gives `human` whatever the floor.
///
/// Under `dangerously-auto` the judgement layer is `not-run`, and `would_be` and `effective` are
/// `auto` exactly on a usable clean floor. `acts` is always false.
pub fn decide(inputs: &Inputs<'_>) -> Result<Decided, Unusable> {
    let config = config::load(&inputs.config.path, &inputs.config.bytes)?;
    let view = config::view_of(&config, inputs.components)?;
    std::str::from_utf8(inputs.plan).map_err(|error| {
        Unusable::new(format!(
            "cannot read the plan {}: it is not UTF-8 at byte {}",
            inputs.plan_path,
            error.valid_up_to()
        ))
    })?;
    let landing = config.landing();
    let mode = landing.mode;
    let document = match (mode, inputs.landing) {
        (Mode::Human, _) => return Err(Unusable::new(HUMAN_REFUSED)),
        (Mode::DangerouslyAuto, Some(_)) => return Err(Unusable::new(LANDING_REFUSED)),
        (Mode::DangerouslyAuto, None) => None,
        (Mode::Shadow | Mode::Judged, None) => return Err(Unusable::new(landing_required(mode))),
        (Mode::Shadow | Mode::Judged, Some(document)) => Some(document),
    };
    let min_confidence = u32::try_from(landing.min_confidence)
        .map_err(|_| Unusable::new("config: pipeline.landing.min_confidence is out of range"))?;

    let plan = bind(inputs.plan_path, inputs.plan);
    let facts = verdict::read_facts(
        inputs.facts,
        inputs.pr,
        &inputs.base.commit.0,
        &inputs.head.commit.0,
    );
    let binding = verdict::Binding {
        plan: &plan.sha256,
        facts: facts.sha256.as_deref(),
        base: &inputs.base.commit.0,
        head: &inputs.head.commit.0,
        merge_base: inputs.merge_base.map(|m| m.0.as_str()),
        components: inputs.components,
        config: &inputs.config.path,
        mode: mode.name(),
    };
    let floor = verdict::floor_layer(inputs.verdict, &binding, &facts.problems);
    let judgement = document
        .as_ref()
        .map_or_else(not_run_layer, judgement_layer);
    // only a usable floor is bound to these facts
    let steers = if floor.status == LayerStatus::Usable {
        verdict::judged_steers(facts.tree.as_ref())
    } else {
        Vec::new()
    };
    let (would_be, effective, reasons) =
        judge(mode, landing.min_confidence, &floor, &judgement, &steers);
    let record = LandingDecisionRecord {
        tool: LandingDecisionRecord::TOOL.to_owned(),
        version: LandingDecisionRecord::VERSION,
        approval: STAGE.to_owned(),
        subject: LandingSubject {
            pr: PrNumber(inputs.pr),
            issue: issue_of(facts.tree.as_ref()),
            components: inputs.components.to_vec(),
            plan,
            base: inputs.base.clone(),
            head: inputs.head.clone(),
            config: ConfigRef {
                path: inputs.config.path.clone(),
                commit: inputs.base.commit.clone(),
            },
        },
        mode,
        min_confidence,
        layers: LandingLayers { floor, judgement },
        would_be,
        effective,
        reasons,
        acts: false,
        inputs: LandingInputs {
            facts: FactsInput {
                path: inputs.facts_path.to_owned(),
                sha256: facts.sha256.clone(),
            },
            approval: verdict::approval_inputs(facts.tree.as_ref()),
            steers,
        },
        agents: agents(config.value(), document.and_then(|d| d.model)),
    };
    let text = json::to_json(&record)
        .map(|tree| json::to_file_text(&tree, Style::DISK))
        .map_err(|_| Unusable::new("the landing decision record cannot be written as JSON"))?;
    let comment = comment::comment(&record);
    Ok(Decided {
        record,
        text,
        comment,
        warnings: view.warnings,
    })
}
