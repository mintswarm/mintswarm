//! The facts check and the floor layer: the landing facts and the landing floor's verdict as
//! `read_facts`, `approval_inputs`, `verdict_problems` and `floor_layer` in
//! `.mintswarm/dogfood/landing/decision.py` read them.
//!
//! The verdict is checked for shape and held to its bindings, never recomputed. Every problem is
//! a fixed string that quotes neither file.

use mintswarm_domain::records::{
    ApprovalInputs, ApprovalRef, Json, JudgedSteer, KickoffRecord, LandingFloorLayer, LayerStatus,
    RuleResult, Verdict,
};

use crate::binding::digest;
use crate::landing_floor::{DIFF_RULES, RULES};
use crate::plan_decision::Input;
use crate::plan_decision::envelope::read_keeping_surrogates;
use crate::plan_decision::verdict::{get, is, is_rule};

/// The floor verdict's path, as the layer names it.
pub const VERDICT: &str = ".mintswarm/job/outputs/landing-floor.json";

/// The verdict's keys, in `landing/floor.py`'s order.
const FLOOR_KEYS: [&str; 14] = [
    "tool",
    "version",
    "plan",
    "facts",
    "components",
    "base",
    "head",
    "merge_base",
    "config",
    "mode",
    "verdict",
    "rules",
    "not_evaluated",
    "evidence",
];
const FLOOR_TOOL: &str = "mintswarm-landing-floor";
const FLOOR_VERSION: i64 = 4;
const FACTS_TOOL: &str = "mintswarm-landing-facts";
const FACTS_VERSION: i64 = 3;
/// The kickoff records the facts' approval may bind, in `decision.py`'s order.
const KICKOFF_KINDS: [&str; 3] = ["decision", "kickoff_floor", "assessment"];

/// The facts file as the decision read it.
#[derive(Clone, Debug, PartialEq)]
pub struct Facts {
    /// The file's sha256, `None` when it is missing or cannot be read.
    pub sha256: Option<String>,
    /// The facts, only when there are no problems.
    pub tree: Option<Json>,
    /// Fixed problems, in `read_facts`'s order; empty when the facts are usable.
    pub problems: Vec<String>,
}

/// Strict JSON as `floor.py`'s `strict_json` reads it, keeping lone surrogates; `None` for bytes
/// that are not UTF-8 or text that is not strict JSON.
fn strict_json(bytes: &[u8]) -> Option<Json> {
    let text = std::str::from_utf8(bytes).ok()?;
    read_keeping_surrogates(text).ok().map(|(value, _)| value)
}

/// Whether `value` is the integer `n`, never a bool or a float.
fn is_int(value: Option<&Json>, n: i64) -> bool {
    matches!(value, Some(Json::Int(v)) if *v == n)
}

/// The facts `input`, held to the PR number and the resolved commits: `read_facts`.
pub fn read_facts(input: Input<'_>, pr: u64, base: &str, head: &str) -> Facts {
    let bytes = match input {
        Input::Missing | Input::Unreadable => {
            return Facts {
                sha256: None,
                tree: None,
                problems: vec!["the facts file is missing or cannot be read".to_owned()],
            };
        }
        Input::Bytes(bytes) => bytes,
    };
    let sha256 = Some(digest(bytes));
    let unusable = |problem: &str| Facts {
        sha256: sha256.clone(),
        tree: None,
        problems: vec![problem.to_owned()],
    };
    let Some(facts) = strict_json(bytes) else {
        return unusable("the facts file is not strict JSON");
    };
    if !matches!(facts, Json::Object(_)) {
        return unusable("the facts file is not a JSON object");
    }
    let mut problems = Vec::new();
    if !is(get(&facts, "tool"), FACTS_TOOL) || !is_int(get(&facts, "version"), FACTS_VERSION) {
        problems.push("the facts file's tool or version is not collect-facts.py's");
    }
    if !is(get(&facts, "head"), head) {
        problems.push("the facts file's head does not match --head");
    }
    if !is(get(&facts, "base"), base) {
        problems.push("the facts file's base does not match --base");
    }
    if !i64::try_from(pr).is_ok_and(|pr| is_int(get(&facts, "pr"), pr)) {
        problems.push("the facts file's pr does not match --pr");
    }
    Facts {
        sha256,
        tree: problems.is_empty().then_some(facts),
        problems: problems.into_iter().map(str::to_owned).collect(),
    }
}

fn text(value: Option<&Json>) -> Option<String> {
    match value {
        Some(Json::String(s)) => Some(s.clone()),
        _ => None,
    }
}

/// The approval the usable `facts` record, as an input no branch decides on: `approval_inputs`.
/// A value that is not a string is `None`, as is an `approval_ref` that is neither a string nor
/// an integer.
pub fn approval_inputs(facts: Option<&Json>) -> ApprovalInputs {
    let approval = facts
        .and_then(|facts| get(facts, "approval"))
        .filter(|a| matches!(a, Json::Object(_)));
    let Some(approval) = approval else {
        return ApprovalInputs {
            approver: None,
            approved_at: None,
            approval_ref: None,
            kickoff_records: Vec::new(),
        };
    };
    let approval_ref = match get(approval, "approval_ref") {
        Some(Json::String(s)) => Some(ApprovalRef::Text(s.clone())),
        Some(Json::Int(i)) => Some(ApprovalRef::Int(*i)),
        Some(Json::UInt(u)) => Some(ApprovalRef::UInt(*u)),
        _ => None,
    };
    let kickoff_records = KICKOFF_KINDS
        .iter()
        .filter_map(|kind| {
            let entry = get(approval, kind).filter(|e| matches!(e, Json::Object(_)))?;
            Some(KickoffRecord {
                kind: (*kind).to_owned(),
                path: text(get(entry, "path")),
                sha256: text(get(entry, "sha256")),
            })
        })
        .collect();
    ApprovalInputs {
        approver: text(get(approval, "approver")),
        approved_at: text(get(approval, "approved_at")),
        approval_ref,
        kickoff_records,
    }
}

/// The steers of the usable `facts`, each bound to its text by its sha256; none when any entry has
/// no text, as in facts captured before they held it, or is not a whole steer.
pub fn judged_steers(facts: Option<&Json>) -> Vec<JudgedSteer> {
    let Some(Json::Array(steers)) = facts.and_then(|facts| get(facts, "steers")) else {
        return Vec::new();
    };
    steers
        .iter()
        .map(|steer| {
            let body = text(get(steer, "body"))?;
            Some(JudgedSteer {
                url: text(get(steer, "url"))?,
                author: text(get(steer, "author"))?,
                time: text(get(steer, "time"))?,
                edited_at: text(get(steer, "edited_at")),
                trusted: matches!(get(steer, "trusted"), Some(Json::Bool(true))),
                state: text(get(steer, "state")),
                sha256: digest(body.as_bytes()),
            })
        })
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}

/// What the verdict is held to: the digests of the plan and the facts file, the resolved commits
/// and their merge base, the components, the config's source path and the landing mode at the
/// base.
#[derive(Clone, Copy, Debug)]
pub struct Binding<'a> {
    /// The plan's sha256.
    pub plan: &'a str,
    /// The facts file's sha256, `None` when it is missing or cannot be read.
    pub facts: Option<&'a str>,
    /// The base commit.
    pub base: &'a str,
    /// The head commit.
    pub head: &'a str,
    /// The merge base, `None` when there is none.
    pub merge_base: Option<&'a str>,
    /// The issue's components, in the issue's order.
    pub components: &'a [String],
    /// The path of the config's source document at the base.
    pub config: &'a str,
    /// `pipeline.landing.mode` at the base.
    pub mode: &'a str,
}

/// `bound`: an object whose `key` is `expected`, which must be known.
fn bound(value: &Json, key: &str, expected: Option<&str>) -> bool {
    expected.is_some_and(|expected| is(get(value, key), expected))
}

fn string_list(value: &Json) -> Option<Vec<&str>> {
    match value {
        Json::Array(items) => items
            .iter()
            .map(|item| match item {
                Json::String(s) => Some(s.as_str()),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

/// The problems `verdict_problems` finds with `verdict`, in its order, with its early returns.
pub fn verdict_problems(verdict: &Json, binding: &Binding<'_>) -> Vec<String> {
    let Json::Object(entries) = verdict else {
        return vec!["the floor verdict is not a JSON object".to_owned()];
    };
    if entries.iter().map(|(k, _)| k.as_str()).ne(FLOOR_KEYS) {
        return vec!["the floor verdict's keys are not landing/floor.py's, in order".to_owned()];
    }
    let field = |index: usize| &entries[index].1;
    let mut problems: Vec<String> = Vec::new();
    let mut push = |problem: &str| problems.push(problem.to_owned());
    if !is(Some(field(0)), FLOOR_TOOL) || !is_int(Some(field(1)), FLOOR_VERSION) {
        push("the floor verdict's tool or version is not landing/floor.py's");
    }
    if !bound(field(2), "sha256", Some(binding.plan)) {
        push("the floor verdict's plan.sha256 does not match the plan");
    }
    if !bound(field(3), "sha256", binding.facts) {
        push("the floor verdict's facts.sha256 does not match the facts file");
    }
    if !bound(field(5), "commit", Some(binding.base)) {
        push("the floor verdict's base.commit does not match the base");
    }
    if !bound(field(6), "commit", Some(binding.head)) {
        push("the floor verdict's head.commit does not match the head");
    }
    if !binding
        .merge_base
        .is_some_and(|merge| is(Some(field(7)), merge))
    {
        push("the floor verdict's merge_base does not match the merge base");
    }
    let components = string_list(field(4)).is_some_and(|names| names == binding.components);
    if !components {
        push("the floor verdict's components do not match --components");
    }
    if !is(Some(field(9)), binding.mode) {
        push("the floor verdict's mode does not match the base config");
    }
    if !is(Some(field(8)), binding.config) {
        push(&format!(
            "the floor verdict's config is not {}",
            binding.config
        ));
    }
    let rules = match field(11) {
        Json::Array(rules) if rules.iter().all(is_rule) => rules,
        _ => {
            push("the floor verdict's rules are not well formed");
            return problems;
        }
    };
    let Some(skipped) = string_list(field(12)) else {
        push("the floor verdict's not_evaluated is not a list of rule identifiers");
        return problems;
    };
    let names: Vec<&str> = rules
        .iter()
        .filter_map(|rule| match get(rule, "rule") {
            Some(Json::String(name)) => Some(name.as_str()),
            _ => None,
        })
        .collect();
    let expected: Vec<&str> = RULES
        .iter()
        .copied()
        .filter(|name| !skipped.contains(name))
        .collect();
    if !(skipped.is_empty() || skipped == DIFF_RULES) || names != expected {
        push(
            "the floor verdict's rule identifiers are not landing/floor.py's, in order, with none \
             or only the diff rules not evaluated",
        );
        return problems;
    }
    let is_hit = |rule: &Json| is(get(rule, "result"), "hit");
    let footprint_hit = rules.first().is_some_and(is_hit);
    if skipped.is_empty() == footprint_hit {
        push("the floor verdict's not_evaluated does not follow its footprint result");
    }
    match string_list(field(13)) {
        None => push("the floor verdict's evidence is not a list of strings"),
        Some(evidence) if !evidence.is_empty() && footprint_hit => {
            push("the floor verdict's evidence is not empty after a footprint hit");
        }
        Some(_) => {}
    }
    let hit = rules.iter().any(is_hit);
    if !is(Some(field(10)), if hit { "hit" } else { "clean" }) {
        push("the floor verdict's verdict does not agree with its rules");
    }
    problems
}

fn strings(value: Option<&Json>) -> Vec<String> {
    value
        .and_then(string_list)
        .map(|items| items.into_iter().map(str::to_owned).collect())
        .unwrap_or_default()
}

/// A well-formed rule of the verdict as the record holds it.
fn rule_result(rule: &Json) -> RuleResult {
    let hit = is(get(rule, "result"), "hit");
    RuleResult {
        rule: text(get(rule, "rule")).unwrap_or_default(),
        result: if hit { Verdict::Hit } else { Verdict::Clean },
        reasons: strings(get(rule, "reasons")),
    }
}

/// The floor layer for the verdict `input`, held to `binding`, with the facts problems
/// `facts_problems` appended in every branch: `floor_layer`.
pub fn floor_layer(
    input: Input<'_>,
    binding: &Binding<'_>,
    facts_problems: &[String],
) -> LandingFloorLayer {
    let mut layer = LandingFloorLayer {
        status: LayerStatus::Unusable,
        problems: Vec::new(),
        path: VERDICT.to_owned(),
        sha256: None,
        verdict: None,
        rules: Vec::new(),
        not_evaluated: Vec::new(),
        evidence: Vec::new(),
    };
    let with_facts = |problems: Vec<String>| {
        let mut problems = problems;
        problems.extend_from_slice(facts_problems);
        problems
    };
    let bytes = match input {
        Input::Missing => {
            layer.problems = with_facts(vec!["the floor verdict is missing".to_owned()]);
            return layer;
        }
        Input::Unreadable => {
            layer.problems = with_facts(vec!["the floor verdict cannot be read".to_owned()]);
            return layer;
        }
        Input::Bytes(bytes) => bytes,
    };
    layer.sha256 = Some(digest(bytes));
    let Some(verdict) = strict_json(bytes) else {
        layer.problems = with_facts(vec!["the floor verdict is not strict JSON".to_owned()]);
        return layer;
    };
    let problems = with_facts(verdict_problems(&verdict, binding));
    if !problems.is_empty() {
        layer.problems = problems;
        return layer;
    }
    let rules: Vec<RuleResult> = match get(&verdict, "rules") {
        Some(Json::Array(rules)) => rules.iter().map(rule_result).collect(),
        _ => Vec::new(),
    };
    layer.status = LayerStatus::Usable;
    layer.verdict = Some(if is(get(&verdict, "verdict"), "hit") {
        Verdict::Hit
    } else {
        Verdict::Clean
    });
    layer.rules = rules;
    layer.not_evaluated = strings(get(&verdict, "not_evaluated"));
    layer.evidence = strings(get(&verdict, "evidence"));
    layer
}
