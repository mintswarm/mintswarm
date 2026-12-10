//! The comments `decision.py` prints: the auto-approval comment and the shadow record, with
//! their rows, as `comment`, `shadow_comment` and their helpers write them.

use mintswarm_domain::hosting::artefact_url;
use mintswarm_domain::records::{
    Band, Decision, DecisionRecord, Doubt, FloorLayer, Json, JudgementLayer, LandingJudgementLayer,
    LayerStatus, Verdict,
};

use super::decision::PENDING_DECISION;
use super::{AUTHORITY_TRIGGERS, code_list, span, span_of};
use crate::json;
use crate::plan_decision::envelope::band_name;
use crate::plan_decision::hit_rules;
use crate::plan_floor::RULES;
use crate::plan_floor::footprint::{Dependency, Footprint};
use crate::plan_floor::rules::{Package, get, parse_screen};

fn is_usable(layer: &FloorLayer) -> bool {
    layer.status == LayerStatus::Usable
}

/// The floor's result in a row: clean with the rule count, the hit rules, or `unusable`.
pub fn floor_line(layer: &FloorLayer) -> String {
    if !is_usable(layer) {
        return "unusable".to_owned();
    }
    if layer.verdict == Some(Verdict::Clean) {
        format!("clean, {} of {} rules", layer.rules.len(), RULES.len())
    } else {
        format!("hit on {}", code_list(hit_rules(layer)))
    }
}

/// The fields of a judgement layer the Confidence, Hard triggers and Doubt rows read, borrowed
/// from the plan decision's layer or the landing decision's, so both comments render them alike.
#[derive(Clone, Copy, Debug)]
pub struct JudgementView<'a> {
    /// `usable`, `unusable` or `not-run`.
    pub status: LayerStatus,
    /// The envelope's band.
    pub band: Option<Band>,
    /// The envelope's confidence.
    pub confidence: Option<u32>,
    /// The envelope's hard triggers, of either kind.
    pub hard_triggers: &'a [String],
    /// The envelope's doubts.
    pub doubts: &'a [Doubt],
    /// The envelope's reason as its only entry.
    pub reasons: &'a [String],
}

impl<'a> From<&'a JudgementLayer> for JudgementView<'a> {
    fn from(layer: &'a JudgementLayer) -> Self {
        Self {
            status: layer.status,
            band: layer.band,
            confidence: layer.confidence,
            hard_triggers: &layer.hard_triggers,
            doubts: &layer.doubts,
            reasons: &layer.reasons,
        }
    }
}

impl<'a> From<&'a LandingJudgementLayer> for JudgementView<'a> {
    fn from(layer: &'a LandingJudgementLayer) -> Self {
        Self {
            status: layer.status,
            band: layer.band,
            confidence: layer.confidence,
            hard_triggers: &layer.hard_triggers,
            doubts: &layer.doubts,
            reasons: &layer.reasons,
        }
    }
}

/// ` · requires the maintainer: ` and the triggers of the `authority` set the layer lists, in code
/// spans; empty when it lists none.
pub(crate) fn requires_maintainer(layer: JudgementView<'_>, authority: &[&str]) -> String {
    let listed = code_list(
        layer
            .hard_triggers
            .iter()
            .map(String::as_str)
            .filter(|t| authority.contains(t)),
    );
    if listed.is_empty() {
        String::new()
    } else {
        format!(" · requires the maintainer: {listed}")
    }
}

/// The band and score, then ` · requires the maintainer: …` for the triggers of the `authority`
/// set listed, the threshold and the reason; or `unusable` with the threshold.
pub fn confidence_line(
    layer: JudgementView<'_>,
    min_confidence: u32,
    authority: &[&str],
) -> String {
    let (LayerStatus::Usable, Some(band), Some(confidence)) =
        (layer.status, layer.band, layer.confidence)
    else {
        return format!("unusable (min_confidence {min_confidence})");
    };
    let requires = requires_maintainer(layer, authority);
    let reason = layer.reasons.first().map_or("", String::as_str);
    format!(
        "`{} · {confidence}`{requires} (min_confidence {min_confidence}), {}",
        band_name(band),
        span(reason)
    )
}

/// The Confidence, Hard triggers and Doubt rows; `suffix` follows the Confidence row. The
/// Hard triggers row lists the triggers outside the `authority` set.
pub fn judgement_rows(
    layer: JudgementView<'_>,
    min_confidence: u32,
    suffix: &str,
    authority: &[&str],
) -> Vec<String> {
    let mut rows = vec![format!(
        "- **Confidence:** {}{suffix}",
        confidence_line(layer, min_confidence, authority)
    )];
    if layer.status != LayerStatus::Usable {
        return rows;
    }
    rows.push(hard_triggers_row(
        layer
            .hard_triggers
            .iter()
            .map(String::as_str)
            .filter(|t| !authority.contains(t)),
    ));
    rows.extend(layer.doubts.iter().map(doubt_row));
    rows
}

/// The Hard triggers row: `- **Hard triggers:** ` and the `triggers` in code spans, or `none`.
pub fn hard_triggers_row<'a>(triggers: impl IntoIterator<Item = &'a str>) -> String {
    let triggers = code_list(triggers);
    let triggers = if triggers.is_empty() {
        "none".to_owned()
    } else {
        triggers
    };
    format!("- **Hard triggers:** {triggers}")
}

/// The Doubt row of `doubt`: its statement, consequence and resolution, each as a span.
pub fn doubt_row(doubt: &Doubt) -> String {
    format!(
        "- **Doubt:** {}; if wrong: {}; resolved by: {}",
        span(&doubt.statement),
        span(&doubt.consequence),
        span(&doubt.resolution)
    )
}

/// A value of the screen record as a code span: `unknown` when absent or null, JSON's words for
/// booleans.
pub fn evidence(value: Option<&Json>) -> String {
    match value {
        None | Some(Json::Null) => "`unknown`".to_owned(),
        Some(Json::Bool(true)) => "`true`".to_owned(),
        Some(Json::Bool(false)) => "`false`".to_owned(),
        Some(other) => span_of(other),
    }
}

/// `container[key]` when `container` is an object, else none.
fn field<'j>(container: Option<&'j Json>, key: &str) -> Option<&'j Json> {
    match container {
        Some(Json::Object(entries)) => get(entries, key),
        _ => None,
    }
}

/// The package's disqualifiers, each with its advisory ids or the name it imitates, or `none`.
fn disqualifier_text(package: &Package<'_>) -> String {
    let problems = get(package.fields, "problems");
    let mut parts = Vec::new();
    for item in &package.disqualifiers {
        let mut text = format!("`{item}`");
        if *item == "advisory" {
            let ids: Vec<String> = match field(problems, "advisories") {
                Some(Json::Array(advisories)) => advisories
                    .iter()
                    .filter_map(|a| field(Some(a), "id"))
                    .filter(|id| **id != Json::Null)
                    .map(span_of)
                    .collect(),
                _ => Vec::new(),
            };
            if !ids.is_empty() {
                text.push_str(&format!(" ({})", ids.join(", ")));
            }
        } else if *item == "typosquat"
            && let Some(of) = field(problems, "typosquat_of").filter(|v| **v != Json::Null)
        {
            text.push_str(&format!(" of {}", span_of(of)));
        }
        parts.push(text);
    }
    if parts.is_empty() {
        "none".to_owned()
    } else {
        parts.join(", ")
    }
}

/// What a Package row shows for one declared package.
enum Screened<'p, 'j> {
    /// The screen record's entry for it.
    Entry(&'p Package<'j>),
    /// Why there is none.
    Missing(&'static str),
}

/// The Package row of one declared package: its screen results, or why there are none.
fn package_row(dependency: &Dependency, package: Screened<'_, '_>) -> String {
    let head = format!(
        "- **Package:** {} in {}",
        span(&dependency.name),
        span(&dependency.manifest)
    );
    let package = match package {
        Screened::Missing(why) => return format!("{head}: {why}"),
        Screened::Entry(package) => package,
    };
    let mut status = format!(
        "`{}`",
        if package.unscreened {
            "unscreened"
        } else {
            "screened"
        }
    );
    if package.unscreened {
        status.push_str(&format!(" ({})", span(package.reason)));
    }
    let entry = |key: &str| get(package.fields, key);
    let dependencies = entry("dependencies");
    let author = entry("author");
    let establishment = entry("establishment");
    format!(
        "{head}, version {}; status {status}; disqualifiers: {}; dependencies {} direct, {} \
         transitive; publisher {}, publisher_changed {}; age_days {}, releases {}",
        evidence(entry("version")),
        disqualifier_text(package),
        evidence(field(dependencies, "direct")),
        evidence(field(dependencies, "transitive")),
        evidence(field(author, "publisher")),
        evidence(field(author, "publisher_changed")),
        evidence(field(establishment, "age_days")),
        evidence(field(establishment, "releases")),
    )
}

/// One Package row per declared package of `footprint` (none when it is unreadable), from the
/// screen record's text `screen`, or `None` when no record is given: `package_rows`.
pub fn package_rows(screen: Option<&str>, footprint: Option<&Footprint>) -> Vec<String> {
    let Some(declared) = footprint
        .map(|f| &f.new_dependencies)
        .filter(|d| !d.is_empty())
    else {
        return Vec::new();
    };
    let Some(text) = screen else {
        return declared
            .iter()
            .map(|dep| package_row(dep, Screened::Missing("no screen record (`--screen`)")))
            .collect();
    };
    let record = json::read(text).ok();
    let packages = record.as_ref().map(parse_screen);
    let Some(Ok(mut listed)) = packages else {
        return declared
            .iter()
            .map(|dep| package_row(dep, Screened::Missing("the screen record is not usable")))
            .collect();
    };
    let mut rows = Vec::with_capacity(declared.len());
    for dep in declared {
        let at = listed
            .iter()
            .position(|p| (p.name, p.manifest) == (dep.name.as_str(), dep.manifest.as_str()));
        match at {
            None => rows.push(package_row(
                dep,
                Screened::Missing("not in the screen record"),
            )),
            Some(at) => {
                let package = listed.remove(at);
                rows.push(package_row(dep, Screened::Entry(&package)));
            }
        }
    }
    rows
}

/// The link to the assessment artefact the judgement layer records, rendered from `repo`, the
/// record's issue and the artefact's number; empty when the layer records none (`not-run`).
pub fn assessment_link(record: &DecisionRecord, repo: &str) -> String {
    record
        .layers
        .judgement
        .artefact
        .map(|number| artefact_url(repo, record.subject.issue.0, number))
        .unwrap_or_default()
}

/// The auto-approval comment: `comment`. `repo` is the repository the issue is in, `owner/name`,
/// which the assessment's link is rendered with. `glossary` is the glossary part,
/// [`glossary_part`](super::glossary::glossary_part), a paragraph after the rows. With a `not-run`
/// judgement, under `dangerously-auto`, one Assessment row says so in place of the judgement rows.
pub fn comment(
    record: &DecisionRecord,
    repo: &str,
    packages: &[String],
    glossary: &[String],
) -> String {
    let floor = &record.layers.floor;
    let judgement = &record.layers.judgement;
    let mut lines = vec![
        "### Plan approved without a human".to_owned(),
        String::new(),
        "mintswarm's plan-approval decision approved the plan for this issue without a human."
            .to_owned(),
        String::new(),
        format!(
            "- **Mode:** `{}`, base commit `{}`",
            record.mode.name(),
            record.subject.base.commit.0
        ),
        format!("- **Floor:** {}", floor_line(floor)),
    ];
    lines.extend(packages.iter().cloned());
    if judgement.status == LayerStatus::NotRun {
        lines.push(format!(
            "- **Assessment:** not run: mode `{}` approves on a clean floor alone.",
            record.mode.name()
        ));
    } else {
        lines.extend(judgement_rows(
            judgement.into(),
            record.min_confidence,
            "",
            &AUTHORITY_TRIGGERS,
        ));
        lines.push(format!(
            "- **Assessment:** {}, judged by {} with {}",
            span(&assessment_link(record, repo)),
            span(&judgement.harness),
            span(&judgement.model)
        ));
    }
    lines.push(String::new());
    lines.extend(glossary.iter().cloned());
    lines.push(String::new());
    lines.push(
        "**To veto:** a trusted author comments on this issue with `veto` as the first line. \
         Until implement finishes, a veto cancels the job and returns the issue to awaiting plan \
         approval; after that, it is a rejection at PR approval."
            .to_owned(),
    );
    lines.push(String::new());
    lines.push("PR approval stays with a human in every mode.".to_owned());
    lines.join("\n") + "\n"
}

/// The footprint in brief: `footprint_brief`.
pub fn footprint_brief(footprint: Option<&Footprint>) -> String {
    match footprint {
        None => "not readable (a `footprint` hit)".to_owned(),
        Some(f) => format!(
            "{} files ({} new), about {} lines, {} declared packages",
            f.files.len(),
            f.new_files.len(),
            f.estimated_lines,
            f.new_dependencies.len()
        ),
    }
}

/// The shadow-record comment: `shadow_comment`. `repo` is the repository the issue is in,
/// `owner/name`, which the assessment's link is rendered with.
pub fn shadow_comment(
    record: &DecisionRecord,
    repo: &str,
    footprint: Option<&Footprint>,
    packages: &[String],
) -> String {
    let floor = &record.layers.floor;
    let judgement = &record.layers.judgement;
    let subject = &record.subject;
    let configured = if judgement.as_configured {
        "as configured".to_owned()
    } else {
        format!(
            "not as configured: expected {} with {}",
            span(judgement.expected.harness.as_deref().unwrap_or("None")),
            span(judgement.expected.model.as_deref().unwrap_or("None"))
        )
    };
    let assess = format!(
        "{} with {}, {configured}; artifact {}",
        span(&judgement.harness),
        span(&judgement.model),
        span(&assessment_link(record, repo))
    );
    let floor_detail = if is_usable(floor) {
        let clean: Vec<&str> = floor
            .rules
            .iter()
            .filter(|r| r.result == Verdict::Clean)
            .map(|r| r.rule.as_str())
            .collect();
        let clean = if clean.is_empty() {
            "none".to_owned()
        } else {
            code_list(clean)
        };
        let code = if floor.verdict == Some(Verdict::Clean) {
            0
        } else {
            1
        };
        let mut detail = format!(
            "{} (`floor.py` exit {code}); clean: {clean}",
            floor_line(floor)
        );
        if !floor.not_evaluated.is_empty() {
            detail.push_str(&format!(
                "; not evaluated: {}",
                code_list(floor.not_evaluated.iter().map(String::as_str))
            ));
        }
        detail
    } else {
        format!("unusable: {}", floor.problems.join("; "))
    };
    let suffix = if judgement.status == LayerStatus::Usable {
        String::new()
    } else {
        format!(": {}", judgement.problems.join("; "))
    };
    let decision = |d| match d {
        Decision::Auto => "auto",
        Decision::Human => "human",
    };
    let mut lines = vec![
        "### Shadow record: plan approval".to_owned(),
        String::new(),
        "Mode `shadow`: this plan goes to the maintainer. Below is what plan approval judged, for \
         comparison with the maintainer's decision."
            .to_owned(),
        String::new(),
        format!(
            "- **Plan:** {}, sha256 `{}`; footprint: {}",
            span(&subject.plan.path),
            subject.plan.sha256,
            footprint_brief(footprint)
        ),
        format!("- **Assess:** stage `assess`, {assess}"),
    ];
    lines.extend(judgement_rows(
        judgement.into(),
        record.min_confidence,
        &suffix,
        &AUTHORITY_TRIGGERS,
    ));
    lines.push(format!(
        "- **Floor:** at base commit `{}` (`--base` {}): {floor_detail}",
        subject.base.commit.0,
        span(&subject.base.reference)
    ));
    lines.extend(packages.iter().cloned());
    lines.push(format!(
        "- **Would-be decision:** `{}` (`judged_decision`)",
        decision(record.judged_decision)
    ));
    lines.push(format!("- **Decision:** `{}`", decision(record.decision)));
    lines.push(PENDING_DECISION.to_owned());
    lines.join("\n") + "\n"
}
