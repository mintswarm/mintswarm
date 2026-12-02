//! The plan approval, the coverage of an approved footprint, and the `require-human-paths`,
//! `require-human-components` and `protected` rules: `plan_approval`, `coverage` and
//! `policy_rules` in `.mintswarm/dogfood/landing/floor.py`.
//!
//! The three rules ask a human only about what the approved plan did not cover. A changed path
//! is covered when the plan was approved by a human, the usable footprint declares the exact
//! path, the path is no single entry standing in for a protected directory or one above a
//! protected target, and a gate path has a `gate_changes` entry that starts with `<path>:`.

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_domain::records::{Json, RuleResult};

use super::facts::{get, is_hash};
use super::{Bundle, CONFIG};
use crate::glob::matching;
use crate::json::{Style, dumps};
use crate::markdown::py_strip;
use crate::plan_floor::config::View;
use crate::plan_floor::footprint::Footprint;
use crate::plan_floor::rule;
use crate::py::lower;

/// The CODEOWNERS locations, lowercased.
pub const CODEOWNERS: [&str; 3] = ["codeowners", ".github/codeowners", "docs/codeowners"];

/// The protected directory, lowercased.
pub const PROTECTED_DIR: &str = ".github/workflows";

/// The globs of what is under the protected directory.
pub const PROTECTED_GLOBS: [&str; 1] = [".github/workflows/**"];

/// The decision record's tool: the plan-approval decision's.
pub const DECISION_TOOL: &str = "mintswarm-approval-decision";

/// What an approver login ending in this is: no human.
const BOT_SUFFIX: &str = "[bot]";

/// The settings the three rules read: `pipeline.landing.require_human` and the plan floor's
/// view of the config, for the component paths and the gate words.
pub struct Settings<'c> {
    /// `pipeline.landing.require_human.components`.
    pub rh_components: &'c [String],
    /// `pipeline.landing.require_human.paths`.
    pub rh_paths: &'c [String],
    /// The plan floor's view of the config.
    pub view: &'c View,
}

/// `json.dumps(value, ensure_ascii=False)`, cut to 57 characters and `...` when over 60.
fn brief(value: Option<&Json>) -> String {
    let text = dumps(value.unwrap_or(&Json::Null), Style::LINE);
    if text.chars().count() <= 60 {
        text
    } else {
        let mut cut: String = text.chars().take(57).collect();
        cut.push_str("...");
        cut
    }
}

/// Whether `s` is a login by `collect-facts.py`'s pattern: `[A-Za-z0-9-]+`, optionally followed
/// by `[bot]`.
fn is_login(s: &str) -> bool {
    let name = s.strip_suffix(BOT_SUFFIX).unwrap_or(s);
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// `None` when `approval`, the facts' `approval` (`None` when absent), shows a human approval
/// of the plan whose sha256 is `plan_sha`; otherwise a short cause.
pub fn plan_approval(approval: Option<&Json>, plan_sha: &str) -> Option<String> {
    let Some(approval) = approval else {
        return Some("no approval is recorded".into());
    };
    if !matches!(approval, Json::Object(_)) {
        return Some("the approval is not an object".into());
    }
    let approver = match get(approval, "approver") {
        Some(Json::String(approver)) if is_login(approver) => approver,
        _ => return Some("the approver is not a login".into()),
    };
    if approver.ends_with(BOT_SUFFIX) {
        return Some(format!("the approver {approver} is a bot"));
    }
    let Some(decision) = get(approval, "decision") else {
        return Some("no decision record ties the approval to this plan".into());
    };
    let record = match get(decision, "record") {
        Some(record @ Json::Object(_)) => record,
        _ => return Some("the decision record is malformed".into()),
    };
    let tool = get(record, "tool");
    if tool != Some(&Json::String(DECISION_TOOL.into())) {
        return Some(format!(
            "the decision record's tool is {}, not '{DECISION_TOOL}'",
            brief(tool)
        ));
    }
    let kind = get(record, "approval");
    if kind != Some(&Json::String("plan".into())) {
        return Some(format!(
            "the decision record's approval is {}, not 'plan'",
            brief(kind)
        ));
    }
    match get(record, "decision") {
        Some(Json::String(value)) if value == "auto" => {
            return Some("the plan's decision was auto".into());
        }
        Some(Json::String(value)) if value == "human" => {}
        value => {
            return Some(format!(
                "the plan's decision is {}, not 'human'",
                brief(value)
            ));
        }
    }
    let recorded = get(record, "subject")
        .and_then(|subject| get(subject, "plan"))
        .and_then(|plan| get(plan, "sha256"));
    match recorded {
        Some(Json::String(sha)) if sha == plan_sha => None,
        Some(Json::String(sha)) if is_hash(sha) => Some(format!(
            "the decision record is for plan sha256 {sha}, not this plan's {plan_sha}"
        )),
        other => Some(format!(
            "the decision record is for plan sha256 {}, not this plan's {plan_sha}",
            brief(other)
        )),
    }
}

/// The protected targets: the config, the CODEOWNERS locations, the protected directory and the
/// gate words, as given.
fn targets(view: &View) -> Vec<&str> {
    let mut targets = vec![CONFIG];
    targets.extend(CODEOWNERS);
    targets.push(PROTECTED_DIR);
    targets.extend(view.gate_words.iter().map(|(_, word)| word.as_str()));
    targets
}

/// Each lowercased directory above a protected target, with the first target it is above.
fn above(view: &View) -> BTreeMap<String, String> {
    let mut above = BTreeMap::new();
    for target in targets(view) {
        let lowered = lower(target);
        let segments: Vec<&str> = lowered.split('/').collect();
        for end in 1..segments.len() {
            if segments[..end].iter().all(|segment| !segment.is_empty()) {
                above
                    .entry(segments[..end].join("/"))
                    .or_insert_with(|| target.to_owned());
            }
        }
    }
    above
}

/// What an approved footprint covers: the covered paths, and for each declared gate path
/// without its `gate_changes` entry, why it is still not covered.
struct Coverage {
    covered: BTreeSet<String>,
    missing: BTreeMap<String, String>,
}

fn coverage(
    changed: &[&str],
    footprint: Option<&Footprint>,
    cause: Option<&str>,
    view: &View,
    above: &BTreeMap<String, String>,
) -> Coverage {
    let mut coverage = Coverage {
        covered: BTreeSet::new(),
        missing: BTreeMap::new(),
    };
    let Some(footprint) = footprint.filter(|_| cause.is_none()) else {
        return coverage;
    };
    let declared = footprint.declared();
    let entries: Vec<String> = footprint
        .gate_changes
        .iter()
        .map(|entry| lower(py_strip(entry)))
        .collect();
    let mut gates: BTreeSet<String> = view
        .gate_words
        .iter()
        .map(|(_, word)| lower(word))
        .collect();
    gates.insert(lower(CONFIG));
    for path in changed {
        let lowered = lower(path);
        if !declared.contains(path) || lowered == PROTECTED_DIR || above.contains_key(&lowered) {
            continue;
        }
        let prefix = format!("{lowered}:");
        if gates.contains(&lowered) && !entries.iter().any(|entry| entry.starts_with(&prefix)) {
            coverage.missing.insert(
                (*path).to_owned(),
                format!("{path} is declared, but no gate_changes entry starts with '{path}:'"),
            );
            continue;
        }
        coverage.covered.insert((*path).to_owned());
    }
    coverage
}

/// A rule's result with `floor.py`'s closing reasons: when it hits, why each matched declared
/// gate path is still not covered, then, with no human approval, why the footprint covers
/// nothing.
fn closed(
    name: &str,
    mut reasons: Vec<String>,
    matched: &[&str],
    coverage: &Coverage,
    cause: Option<&str>,
) -> RuleResult {
    if !reasons.is_empty() {
        let mut seen = BTreeSet::new();
        for path in matched {
            if seen.insert(*path)
                && let Some(why) = coverage.missing.get(*path)
            {
                reasons.push(why.clone());
            }
        }
        if let Some(cause) = cause {
            reasons.push(format!(
                "the plan was not approved by a human ({cause}), so the footprint covers none \
                 of these paths"
            ));
        }
    }
    rule(name, reasons)
}

/// The `require-human-paths`, `require-human-components` and `protected` rules, in order, over
/// the bundle's changed paths; `footprint` is the usable footprint, `None` after a `footprint`
/// hit, and `cause` is [`plan_approval`]'s result.
pub fn evaluate(
    bundle: &Bundle,
    settings: &Settings<'_>,
    footprint: Option<&Footprint>,
    cause: Option<&str>,
) -> Vec<RuleResult> {
    let view = settings.view;
    let changed: Vec<&str> = bundle
        .diff
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    let above = above(view);
    let coverage = coverage(&changed, footprint, cause, view, &above);
    let uncovered: Vec<&str> = changed
        .iter()
        .copied()
        .filter(|path| !coverage.covered.contains(*path))
        .collect();
    let no_paths: Vec<String> = Vec::new();
    let paths_of = |component: &str| view.paths.get(component).unwrap_or(&no_paths);
    let mut results = Vec::with_capacity(3);

    let (mut reasons, mut matched) = (Vec::new(), Vec::new());
    for path in &uncovered {
        for glob in matching(settings.rh_paths, path, true) {
            reasons.push(format!("{path} matches require_human.paths {glob}"));
            matched.push(*path);
        }
    }
    results.push(closed(
        "require-human-paths",
        reasons,
        &matched,
        &coverage,
        cause,
    ));

    let (mut reasons, mut matched) = (Vec::new(), Vec::new());
    for component in &bundle.components {
        if !settings.rh_components.contains(component) {
            continue;
        }
        let own_covered = changed
            .iter()
            .filter(|path| !matching(paths_of(component), path, true).is_empty())
            .all(|path| coverage.covered.contains(*path));
        if cause.is_some() || footprint.is_none() || !own_covered {
            reasons.push(format!(
                "the issue's component {component} is in require_human.components"
            ));
        }
    }
    for path in &uncovered {
        for name in settings.rh_components {
            for glob in matching(paths_of(name), path, true) {
                reasons.push(format!(
                    "{path} is in component {name} ({glob}), which requires a human"
                ));
                matched.push(*path);
            }
        }
    }
    results.push(closed(
        "require-human-components",
        reasons,
        &matched,
        &coverage,
        cause,
    ));

    let (mut reasons, mut matched) = (Vec::new(), Vec::new());
    for path in &uncovered {
        let before = reasons.len();
        let lowered = lower(path);
        if lowered == lower(CONFIG) {
            reasons.push(format!("{path} holds the gates and the landing policy"));
        }
        if CODEOWNERS.contains(&lowered.as_str()) {
            reasons.push(format!("{path} is a CODEOWNERS location"));
        }
        for (name, word) in &view.gate_words {
            if lowered == lower(word) {
                reasons.push(format!("{path} is named by gate {name}"));
            }
        }
        for glob in matching(&PROTECTED_GLOBS, path, true) {
            reasons.push(format!("{path} is under .github/workflows/ ({glob})"));
        }
        if lowered == PROTECTED_DIR {
            reasons.push(format!(
                "{path} is the protected directory itself, changed as a single entry"
            ));
        }
        if let Some(target) = above.get(&lowered) {
            reasons.push(format!(
                "{path} is a single entry standing in for a directory above the protected \
                 {target}"
            ));
        }
        if reasons.len() > before {
            matched.push(*path);
        }
    }
    results.push(closed("protected", reasons, &matched, &coverage, cause));
    results
}
