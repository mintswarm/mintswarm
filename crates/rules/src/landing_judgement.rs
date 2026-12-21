//! The landing decision's judgement layer: the landing document's envelope and the landing
//! threshold, as `.mintswarm/dogfood/landing/judgement.py` reads and applies them.
//!
//! The landing document (`.mintswarm/pipelines/agents/landing.md`, "## Output") carries the assess stage's
//! envelope under `envelope` in its `landing` frontmatter, checked by the plan's own
//! `envelope_problems` against [`RULES`]: the landing hard and authority triggers, with the
//! problems naming the `landing document`.
//!
//! - [`judgement`]: the layer's fields for the document's bytes;
//! - [`safety_verdicts`]: the document's safety verdicts, which the record carries beside them;
//! - [`steer_verdicts`]: the document's steer verdicts, read even when the layer is unusable;
//! - [`steer_check`]: the one rule on whether those verdicts settle the steers given after the
//!   plan's approval, which the landing decision and the keeper's judged landing share;
//! - [`judged_decision`]: `auto` only for a clean landing floor and a usable layer with no hard
//!   trigger of either kind at or above the threshold.
//!
//! The landing decision, its record and its shadow comment are not here.

use mintswarm_domain::records::{
    Band, Decision, Doubt, JudgedSteer, LandingFloorLayer, LandingJudgementLayer, LayerStatus,
    Verdict as RuleVerdict,
};
use mintswarm_domain::{ArtefactKind, SafetyVerdict, SteerResult, SteerVerdict};
use mintswarm_proto::frontmatter::KindFrontmatter;

use crate::plan_decision::envelope::{EnvelopeRules, envelope_problems};

/// The noun the problems name the landing document by.
pub const NOUN: &str = "landing document";

/// The landing trigger identifiers a landing document may list, in `judgement.py`'s order.
pub const HARD_TRIGGERS: [&str; 8] = [
    "criterion-not-met",
    "outside-footprint",
    "footprint-unusable",
    "weakens-safeguard",
    "credentials",
    "not-revertible",
    "process-not-passed",
    "inconsistent-inputs",
];

/// The landing triggers that route the change to a person, unless the judged approval paths waive
/// them on a safe verdict, without changing the confidence or the band, in `judgement.py`'s order.
pub const AUTHORITY_TRIGGERS: [&str; 3] = ["weakens-safeguard", "credentials", "not-revertible"];

/// The landing document's envelope rules: the kind `landing`, [`NOUN`], [`HARD_TRIGGERS`] and
/// [`AUTHORITY_TRIGGERS`].
pub const RULES: EnvelopeRules = EnvelopeRules {
    kind: ArtefactKind::Landing,
    noun: NOUN,
    hard: &HARD_TRIGGERS,
    authority: &AUTHORITY_TRIGGERS,
};

/// The landing stage, `.mintswarm/pipelines/agents/landing.md`, whose "## Bands" names the triggers
/// [`HARD_TRIGGERS`] and [`AUTHORITY_TRIGGERS`] are checked against.
pub const STAGE: &str = include_str!("../../../.mintswarm/pipelines/agents/landing.md");

/// The judgement layer's fields that come from the landing document, in `judgement.py`'s order.
/// For an unusable document every field but `status` and `problems` is `None` or empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LandingJudgement {
    /// `usable` or `unusable`.
    pub status: LayerStatus,
    /// Fixed problems that never quote the document; empty when usable.
    pub problems: Vec<String>,
    /// The envelope's confidence, from 0 to 100.
    pub confidence: Option<u32>,
    /// The envelope's band.
    pub band: Option<Band>,
    /// The envelope's hard triggers, of either kind.
    pub hard_triggers: Vec<String>,
    /// The envelope's doubts.
    pub doubts: Vec<Doubt>,
    /// The envelope's reason as its only entry.
    pub reasons: Vec<String>,
}

impl LandingJudgement {
    fn unusable(problem: String) -> Self {
        Self {
            status: LayerStatus::Unusable,
            problems: vec![problem],
            confidence: None,
            band: None,
            hard_triggers: Vec::new(),
            doubts: Vec::new(),
            reasons: Vec::new(),
        }
    }
}

/// The judgement layer's fields for a landing document's `bytes`: `judgement`. A frontmatter that
/// does not read as a landing document's, a missing envelope or one that breaks the rules, a line
/// starting with `Risk:` and bytes that are not UTF-8 are all unusable.
pub fn judgement(bytes: &[u8]) -> LandingJudgement {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return LandingJudgement::unusable(format!("the {NOUN} is not UTF-8"));
    };
    match envelope_problems(text, &RULES) {
        Err(problem) => LandingJudgement::unusable(problem),
        Ok(envelope) => LandingJudgement {
            status: LayerStatus::Usable,
            problems: Vec::new(),
            confidence: Some(envelope.confidence),
            band: Some(envelope.band),
            hard_triggers: envelope.hard_triggers,
            doubts: envelope.doubts,
            reasons: vec![envelope.reason],
        },
    }
}

/// The safety verdicts of a landing document's `bytes`, none when it does not read as one. They
/// count only beside a usable [`judgement`] of the same bytes.
pub fn safety_verdicts(bytes: &[u8]) -> Vec<SafetyVerdict> {
    landing_frontmatter(bytes)
        .and_then(|frontmatter| frontmatter.safety_verdicts().map(<[_]>::to_vec))
        .unwrap_or_default()
}

/// The steer verdicts of a landing document's `bytes`, none when its frontmatter does not read as
/// one. Beside an unusable [`judgement`] they settle nothing, but one that is not `followed`
/// still stops the landing ([`steer_check`]).
pub fn steer_verdicts(bytes: &[u8]) -> Vec<SteerVerdict> {
    landing_frontmatter(bytes)
        .and_then(|frontmatter| frontmatter.steer_verdicts().map(<[_]>::to_vec))
        .unwrap_or_default()
}

/// The frontmatter of a landing document's `bytes`, when it reads as one.
fn landing_frontmatter(bytes: &[u8]) -> Option<KindFrontmatter> {
    let text = std::str::from_utf8(bytes).ok()?;
    let document = crate::frontmatter::read(text).ok()?;
    Some(document.frontmatter).filter(|frontmatter| frontmatter.kind() == ArtefactKind::Landing)
}

/// The landing floor rule that hits on every steer given after the plan's approval.
pub const STEERS_RULE: &str = "steers";

/// What [`steer_check`] finds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SteerCheck<'a> {
    /// The floor's hit rules that still count: every one but [`STEERS_RULE`], and that one too
    /// while a steer is not settled.
    pub open_hits: Vec<&'a str>,
    /// Why the steers are not settled, one sentence each; empty when they are.
    pub unsettled: Vec<String>,
}

/// Whether the steer verdicts of `judgement` settle the recorded `steers` and clear a
/// [`STEERS_RULE`] hit of `floor`. They do only when none of these holds:
///
/// 1. a verdict is not `followed`, on any URL, beside an unusable judgement too;
/// 2. a verdict, of any result, is on a URL that `steers` does not list;
/// 3. a steer of `steers` has no `followed` verdict of a usable judgement;
/// 4. the rule hit, and `steers` does not list as many steers as the hit names.
///
/// The first three count without a hit as well. Every other hit stays open whatever the steers.
pub fn steer_check<'a>(
    floor: &'a LandingFloorLayer,
    judgement: &LandingJudgementLayer,
    steers: &[JudgedSteer],
) -> SteerCheck<'a> {
    let mut unsettled = Vec::new();
    let listed = |url: &str| steers.iter().any(|steer| steer.url == url);
    for verdict in &judgement.steer_verdicts {
        if verdict.result != SteerResult::Followed {
            unsettled.push(format!(
                "the verdict on the steer {} is {}",
                verdict.steer,
                verdict.result.name()
            ));
        }
        if !listed(&verdict.steer) {
            unsettled.push(format!(
                "a verdict is on {}, which is none of the recorded steers",
                verdict.steer
            ));
        }
    }
    let usable = judgement.status == LayerStatus::Usable;
    for steer in steers {
        let result = judgement
            .steer_verdicts
            .iter()
            .find(|verdict| verdict.steer == steer.url)
            .map(|verdict| verdict.result);
        match result {
            Some(SteerResult::Followed) if usable => {}
            None | Some(SteerResult::Followed) => unsettled.push(format!(
                "the steer {} has no followed verdict of a usable judgement",
                steer.url
            )),
            // named above
            Some(SteerResult::NotFollowed | SteerResult::ForAPerson) => {}
        }
    }
    let hits = || {
        floor
            .rules
            .iter()
            .filter(|rule| rule.result == RuleVerdict::Hit)
    };
    let named = hits()
        .find(|rule| rule.rule == STEERS_RULE)
        .map(|rule| rule.reasons.len());
    if let Some(named) = named
        && (named == 0 || named != steers.len())
    {
        unsettled.push(format!(
            "the floor names {named} steers and the record lists {}",
            steers.len()
        ));
    }
    let open_hits = hits()
        .map(|rule| rule.rule.as_str())
        .filter(|rule| *rule != STEERS_RULE || !unsettled.is_empty())
        .collect();
    SteerCheck {
        open_hits,
        unsettled,
    }
}

/// `Auto` when the landing `floor` verdict, which the caller gives as clean when [`steer_check`]
/// leaves no hit open, is clean and the `layer` is usable with no hard
/// trigger of either kind and a confidence of at least `min_confidence`; otherwise `Human`:
/// `judged_decision`.
///
/// It does not rely on the config's validation: a `min_confidence` outside
/// [`mintswarm_config::MIN_CONFIDENCE`] to 100 also gives `Human`.
pub fn judged_decision(
    floor: Option<RuleVerdict>,
    layer: &LandingJudgement,
    min_confidence: u64,
) -> Decision {
    if !(mintswarm_config::MIN_CONFIDENCE..=100).contains(&min_confidence) {
        return Decision::Human;
    }
    if floor != Some(RuleVerdict::Clean)
        || layer.status != LayerStatus::Usable
        || !layer.hard_triggers.is_empty()
    {
        return Decision::Human;
    }
    match layer.confidence {
        Some(confidence) if u64::from(confidence) >= min_confidence => Decision::Auto,
        _ => Decision::Human,
    }
}
