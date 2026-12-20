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
//! - [`judged_decision`]: `auto` only for a clean landing floor and a usable layer with no hard
//!   trigger of either kind at or above the threshold.
//!
//! The landing decision, its record and its shadow comment are not here.

use mintswarm_domain::records::{Band, Decision, Doubt, LayerStatus, Verdict as RuleVerdict};
use mintswarm_domain::{ArtefactKind, SafetyVerdict};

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
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|text| crate::frontmatter::read(text).ok())
        .filter(|document| document.frontmatter.header().artefact == ArtefactKind::Landing)
        .and_then(|document| document.frontmatter.safety_verdicts().map(<[_]>::to_vec))
        .unwrap_or_default()
}

/// `Auto` when the landing `floor` verdict is clean and the `layer` is usable with no hard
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
