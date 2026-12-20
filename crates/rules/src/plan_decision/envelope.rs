//! The envelope check and the plan's judgement layer, as `envelope_problems`, `envelope_fields`
//! and `judgement_layer` in `.mintswarm/dogfood/plan-approval/decision.py` read them.
//!
//! The envelope is the `envelope` key of the document's frontmatter, read through
//! [`crate::frontmatter::read`], which refuses every shape problem: a wrong type, an unknown key,
//! a line break, an unknown band, and a complete reply without an envelope. The check then applies
//! the rules that tie the envelope's fields together against an [`EnvelopeRules`] value: [`PLAN`]
//! for the assessment, and [`crate::landing_judgement::RULES`] for the landing document. No prose
//! is read for the envelope; the body is checked only for its `# ` title and for a line starting
//! with `Risk:`. `judgement_layer` is the plan's layer, built on the check with [`PLAN`].

use mintswarm_domain::records::{Band, Doubt, ExpectedJudge, Json, JudgementLayer, LayerStatus};
use mintswarm_domain::{ArtefactKind, AssessmentEnvelope};

use super::Input;
use crate::binding::digest;
use crate::json::{self, ReadError, ReadErrorKind};
use crate::markdown::py_strip;
use crate::render::{AUTHORITY_TRIGGERS, HARD_TRIGGERS, inert};

/// The assess stage's named bands: identifier, band, display name, lowest and highest
/// confidence, in `decision.py`'s order.
pub const BANDS: [(&str, Band, &str, u32, u32); 5] = [
    ("blocked", Band::Blocked, "Blocked", 0, 0),
    ("uncertain", Band::Uncertain, "Uncertain", 1, 49),
    ("needs-review", Band::NeedsReview, "Needs review", 50, 79),
    ("likely-safe", Band::LikelySafe, "Likely safe", 80, 94),
    ("safe", Band::Safe, "Safe", 95, 100),
];

/// The most doubts an envelope may hold.
const MAX_DOUBTS: usize = 10;

/// What one kind of document's envelope is checked against: the kind its frontmatter names, the
/// noun its problems name it by, the hard trigger identifiers it may list, and those of them that
/// are authority triggers, as `decision.py`'s `envelope_problems` takes them as `kind`, `noun`,
/// `triggers` and `authority`.
#[derive(Clone, Copy, Debug)]
pub struct EnvelopeRules {
    /// The artefact kind the document's frontmatter must name.
    pub kind: ArtefactKind,
    /// The noun the problems name the document by, such as `assessment`.
    pub noun: &'static str,
    /// The hard trigger identifiers the envelope may list.
    pub hard: &'static [&'static str],
    /// The hard triggers that route to a person, unless the judged approval paths waive them on a
    /// safe verdict, listed in any band, never forcing `blocked`.
    pub authority: &'static [&'static str],
}

/// The plan assessment's rules: the kind `assessment`, the noun `assessment` and the plan's
/// trigger sets.
pub const PLAN: EnvelopeRules = EnvelopeRules {
    kind: ArtefactKind::Assessment,
    noun: "assessment",
    hard: &HARD_TRIGGERS,
    authority: &AUTHORITY_TRIGGERS,
};

/// The band's display name, such as `Likely safe`.
pub fn band_name(band: Band) -> &'static str {
    BANDS
        .iter()
        .find(|entry| entry.1 == band)
        .map_or("", |entry| entry.2)
}

/// Whether `text` is not empty once whitespace, control and format characters are removed:
/// `is_text`.
fn is_text(text: &str) -> bool {
    !inert(text).is_empty()
}

/// Whether the envelope keeps every rule that needs no trigger list: a confidence of at most 100
/// within its band's range, no repeated trigger, a reason, at most ten doubts, each with its three
/// texts, at least one under `likely-safe` and none under `safe`.
pub(crate) fn envelope_usable(envelope: &AssessmentEnvelope) -> bool {
    envelope_fields(envelope, "verdict", None).is_ok()
}

/// Problems with the envelope's content, as `envelope_fields` gives the first of them, the
/// envelope named by `noun`. The frontmatter reader has already refused every shape problem.
/// Without `rules` the two checks against the trigger lists are left out.
fn envelope_fields(
    envelope: &AssessmentEnvelope,
    noun: &str,
    rules: Option<&EnvelopeRules>,
) -> Result<(), String> {
    if envelope.confidence > 100 {
        return Err(format!(
            "the {noun}'s confidence is not an integer from 0 to 100"
        ));
    }
    // `BANDS` names every band, so the fallback is never taken.
    let (band_id, low, high) = BANDS
        .iter()
        .find(|entry| entry.1 == envelope.band)
        .map_or(("", 0, 0), |entry| (entry.0, entry.3, entry.4));
    if !(low..=high).contains(&envelope.confidence) {
        return Err(format!(
            "the {noun}'s confidence is outside its band's range"
        ));
    }
    let hard = &envelope.hard_triggers;
    if rules.is_some_and(|rules| !hard.iter().all(|t| rules.hard.contains(&t.as_str()))) {
        return Err(format!(
            "the {noun}'s hard_triggers lists an unknown hard trigger identifier"
        ));
    }
    if hard
        .iter()
        .enumerate()
        .any(|(index, t)| hard[..index].contains(t))
    {
        return Err(format!("the {noun}'s hard_triggers repeats a trigger"));
    }
    if rules.is_some_and(|rules| {
        let unusable = hard.iter().any(|t| !rules.authority.contains(&t.as_str()));
        unusable != (band_id == "blocked")
    }) {
        return Err(format!(
            "the {noun}'s band must be blocked exactly when hard_triggers lists an unusable trigger"
        ));
    }
    if !is_text(&envelope.reason) {
        return Err(format!("the {noun}'s envelope gives no reason"));
    }
    if envelope.doubts.len() > MAX_DOUBTS {
        return Err(format!("the {noun} has more than {MAX_DOUBTS} doubts"));
    }
    if !envelope.doubts.iter().all(|doubt: &Doubt| {
        is_text(&doubt.statement) && is_text(&doubt.consequence) && is_text(&doubt.resolution)
    }) {
        return Err("a doubt has an empty statement, consequence or resolution".to_owned());
    }
    if band_id == "likely-safe" && envelope.doubts.is_empty() {
        return Err(format!("the {noun}'s band is likely-safe without a doubt"));
    }
    if band_id == "safe" && !envelope.doubts.is_empty() {
        return Err(format!("the {noun}'s band is safe with a doubt"));
    }
    Ok(())
}

/// The envelope of a document's `text`, checked against `rules`, or the problem that makes it
/// unusable, as `envelope_problems` gives it: the frontmatter must read as `rules.kind`'s, the
/// body must open with a `# ` title and hold no line starting with `Risk:`, and the frontmatter
/// must carry an envelope that keeps the rules.
pub(crate) fn envelope_problems(
    text: &str,
    rules: &EnvelopeRules,
) -> Result<AssessmentEnvelope, String> {
    let noun = rules.noun;
    let Ok(document) = crate::frontmatter::read(text) else {
        return Err(format!("the {noun}'s frontmatter is not usable"));
    };
    if document.frontmatter.header().artefact != rules.kind {
        return Err(format!(
            "the {noun}'s artefact is not {}",
            rules.kind.as_str()
        ));
    }
    let lines: Vec<&str> = document
        .body
        .split('\n')
        .map(|line| line.trim_end_matches(['\r', ' ', '\t']))
        .collect();
    if lines.iter().any(|line| line.starts_with("Risk:")) {
        return Err(format!("the {noun} has a line starting with 'Risk:'"));
    }
    let title = lines.iter().find(|line| !py_strip(line).is_empty());
    if !title.is_some_and(|line| line.starts_with("# ")) {
        return Err(format!("the {noun} does not start with a '# ' title"));
    }
    let Some(envelope) = document.frontmatter.envelope() else {
        return Err(format!("the {noun} has no envelope"));
    };
    envelope_fields(envelope, noun, Some(rules))?;
    Ok(envelope.clone())
}

/// `text` read as strict JSON as Python reads it, which keeps a `\u` escape of a lone surrogate:
/// the value, with each lone surrogate standing as a code point of the plane-15 private use area
/// (U+F0000 plus its offset from U+D800), and whether it held one.
///
/// Deliberate divergence: a key that holds such a code point as it is and another that holds the
/// lone surrogate it stands for read as duplicates here, and not in Python.
pub(crate) fn read_keeping_surrogates(text: &str) -> Result<(Json, bool), ReadError> {
    match json::read(text) {
        Ok(value) => Ok((value, false)),
        Err(error) if error.kind == ReadErrorKind::LoneSurrogate => {
            json::read(&replace_lone_surrogates(text)).map(|value| (value, true))
        }
        Err(error) => Err(error),
    }
}

/// `text` with every `\u` escape of a lone surrogate inside a JSON string replaced by the code
/// point that stands for it.
fn replace_lone_surrogates(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let unit = |at: usize| -> Option<u32> {
        let digits = chars.get(at..at + 4)?;
        if !digits.iter().all(char::is_ascii_hexdigit) {
            return None;
        }
        u32::from_str_radix(&digits.iter().collect::<String>(), 16).ok()
    };
    let escape = |at: usize| -> Option<u32> {
        (chars.get(at) == Some(&'\\') && chars.get(at + 1) == Some(&'u'))
            .then(|| unit(at + 2))
            .flatten()
    };
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if !in_string {
            in_string = c == '"';
            out.push(c);
            i += 1;
            continue;
        }
        if c == '"' {
            in_string = false;
            out.push(c);
            i += 1;
            continue;
        }
        if c != '\\' {
            out.push(c);
            i += 1;
            continue;
        }
        let taken = match escape(i) {
            Some(0xd800..=0xdbff)
                if escape(i + 6).is_some_and(|low| (0xdc00..=0xdfff).contains(&low)) =>
            {
                12
            }
            Some(lone @ 0xd800..=0xdfff) => {
                out.extend(char::from_u32(0xf0000 + lone - 0xd800));
                i += 6;
                continue;
            }
            Some(_) => 6,
            None => 2,
        };
        let end = (i + taken).min(chars.len());
        out.extend(&chars[i..end]);
        i = end;
    }
    out
}

/// The judgement layer for the assessment `input` at `path`, published as artefact number
/// `artefact` on the issue and judged by `harness` with `model`, against the `expected` judge:
/// `judgement_layer`.
pub(crate) fn judgement_layer(
    input: Input<'_>,
    path: &str,
    artefact: u64,
    harness: &str,
    model: &str,
    expected: &ExpectedJudge,
) -> JudgementLayer {
    let mut layer = JudgementLayer {
        status: LayerStatus::Unusable,
        problems: Vec::new(),
        stage: "assess".to_owned(),
        path: path.to_owned(),
        sha256: None,
        artefact: Some(artefact),
        harness: harness.to_owned(),
        model: model.to_owned(),
        expected: expected.clone(),
        as_configured: expected.harness.as_deref() == Some(harness)
            && expected.model.as_deref() == Some(model),
        confidence: None,
        band: None,
        hard_triggers: Vec::new(),
        doubts: Vec::new(),
        reasons: Vec::new(),
    };
    let bytes = match input {
        Input::Missing => {
            layer.problems = vec!["the assessment is missing".to_owned()];
            return layer;
        }
        Input::Unreadable => {
            layer.problems = vec!["the assessment cannot be read".to_owned()];
            return layer;
        }
        Input::Bytes(bytes) => bytes,
    };
    layer.sha256 = Some(digest(bytes));
    let Ok(text) = std::str::from_utf8(bytes) else {
        layer.problems = vec!["the assessment is not UTF-8".to_owned()];
        return layer;
    };
    match envelope_problems(text, &PLAN) {
        Err(problem) => layer.problems = vec![problem],
        Ok(envelope) => {
            layer.status = LayerStatus::Usable;
            layer.confidence = Some(envelope.confidence);
            layer.band = Some(envelope.band);
            layer.hard_triggers = envelope.hard_triggers;
            layer.doubts = envelope.doubts;
            layer.reasons = vec![envelope.reason];
        }
    }
    layer
}

/// The judgement layer under `dangerously-auto`, which runs no assessment: `not-run`, with no
/// assessment, judge or content, the `expected` judge recorded and `as_configured` false.
pub(crate) fn not_run_layer(expected: &ExpectedJudge) -> JudgementLayer {
    JudgementLayer {
        status: LayerStatus::NotRun,
        problems: Vec::new(),
        stage: "assess".to_owned(),
        path: String::new(),
        sha256: None,
        artefact: None,
        harness: String::new(),
        model: String::new(),
        expected: expected.clone(),
        as_configured: false,
        confidence: None,
        band: None,
        hard_triggers: Vec::new(),
        doubts: Vec::new(),
        reasons: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lone_surrogates_are_kept_and_reported() {
        let (value, lone) = read_keeping_surrogates(r#"{"a": "x \ud800 y"}"#).expect("read");
        assert!(lone);
        assert!(matches!(value, Json::Object(_)));
        let (_, lone) = read_keeping_surrogates(r#"{"a": "😀"}"#).expect("read");
        assert!(!lone);
        assert!(read_keeping_surrogates(r#"{"a": "\ud800", "a": 1}"#).is_err());
        assert!(read_keeping_surrogates(r#"{"a": "\\ud800"}"#).is_ok_and(|(_, lone)| !lone));
    }
}
