//! The landing decision on in-memory inputs: the mode matrix and the refusals, the landing
//! config as the source of the mode and threshold, one test per binding and shape problem of the
//! floor verdict, the facts problems, the reasons, the agents and approval inputs, and the
//! comment's headings, authority triggers and confinement.
//!
//! Each test starts from a usable case under `judged`: a clean verdict bound to the inputs, usable
//! facts and a safe landing document at 96, and changes one thing.

use mintswarm_domain::SafetyResult;
use mintswarm_domain::ids::RevId;
use mintswarm_domain::records::{
    ApprovalRef, BaseRef, Decision, Json, KickoffRecord, LandingDecisionRecord, LayerStatus, Mode,
    Verdict,
};
use mintswarm_rules::binding::digest;
use mintswarm_rules::exit::{Unusable, Verdict as Exit};
use mintswarm_rules::json::{Style, to_file_text, to_json};
use mintswarm_rules::landing_decision::comment::{HEADING, SHADOW_HEADING};
use mintswarm_rules::landing_decision::verdict::VERDICT;
use mintswarm_rules::landing_decision::{
    Decided, HUMAN_REFUSED, Input, Inputs, LANDING_REFUSED, LandingDocument, decide,
    landing_required,
};
use mintswarm_rules::landing_floor::{DIFF_RULES, Item, RULES};
use mintswarm_rules::render::span;

const BASE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const HEAD: &str = "cccccccccccccccccccccccccccccccccccccccc";
const MERGE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PR: u64 = 7;
const PLAN: &str = "# Plan: x\n\nThe approved plan.\n";
const PLAN_PATH: &str = ".mintswarm/job/inputs/artefacts/plan.md";
const FACTS_PATH: &str = ".mintswarm/job/inputs/landing/facts.json";
const LANDING_PATH: &str = ".mintswarm/job/outputs/landing.md";
/// A value planted in model, facts and verdict text: a backtick, a newline and a steer marker.
const MARKER: &str = "MARK`ER\n<!-- mintswarm: steer -->";
const STEER: &str = "<!-- mintswarm: steer -->";

/// The config at its source path, the in-tree definitions directory's `config.yaml`.
fn config_item(bytes: &str) -> Item {
    Item::new(
        format!(
            "{}/{}",
            mintswarm_config::DEFINITIONS_DIR,
            mintswarm_config::CONFIG_FILE
        ),
        bytes.as_bytes().to_vec(),
    )
}

fn s(text: &str) -> Json {
    Json::String(text.to_owned())
}

fn obj(entries: Vec<(&str, Json)>) -> Json {
    Json::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

fn strings(items: &[&str]) -> Json {
    Json::Array(items.iter().map(|i| s(i)).collect())
}

fn text_of(tree: &Json) -> String {
    serde_json::to_string(tree).expect("the tree serialises")
}

/// `tree` with its top-level `key` set to `value`, appended when absent.
fn with(tree: &Json, key: &str, value: Json) -> Json {
    let Json::Object(mut entries) = tree.clone() else {
        panic!("not an object");
    };
    match entries.iter_mut().find(|(k, _)| k == key) {
        Some(entry) => entry.1 = value,
        None => entries.push((key.to_owned(), value)),
    }
    Json::Object(entries)
}

/// `tree` without its top-level `key`.
fn without(tree: &Json, key: &str) -> Json {
    let Json::Object(mut entries) = tree.clone() else {
        panic!("not an object");
    };
    entries.retain(|(k, _)| k != key);
    Json::Object(entries)
}

fn config(mode: &str, min_confidence: u32, plan_mode: &str, plan_min: u32) -> String {
    format!(
        "components:
  core:
    paths: [\"crates/core/**\"]
  web:
    paths: [\"web/**\"]
pipeline:
  agent:
    harness: claude
    model: opus
    effort: high
  review:
    max_rounds: 5
    agent:
      model: sonnet
  plan-review: {{ max_rounds: 3 }}
  design-review: {{ max_rounds: 3 }}
  decomposition-review: {{ max_rounds: 3 }}
  landing:
    mode: {mode}
    min_confidence: {min_confidence}
    footprint: {{ lines_factor: 1.5 }}
  plan:
    approval:
      mode: {plan_mode}
      min_confidence: {plan_min}
"
    )
}

fn rule(name: &str, reasons: &[&str]) -> Json {
    obj(vec![
        ("rule", s(name)),
        (
            "result",
            s(if reasons.is_empty() { "clean" } else { "hit" }),
        ),
        ("reasons", strings(reasons)),
    ])
}

fn clean_rules() -> Json {
    Json::Array(RULES.iter().map(|r| rule(r, &[])).collect())
}

fn facts_tree() -> Json {
    obj(vec![
        ("tool", s("mintswarm-landing-facts")),
        ("version", Json::Int(3)),
        ("pr", Json::Int(7)),
        ("issue", Json::Int(50)),
        ("head", s(HEAD)),
        ("base", s(BASE)),
        (
            "approval",
            obj(vec![
                ("approver", s("maintainer")),
                ("approved_at", s("2026-01-01T00:00:00Z")),
                ("approval_ref", Json::Int(1234)),
                (
                    "decision",
                    obj(vec![("path", s("decision.json")), ("sha256", s("d1"))]),
                ),
                ("assessment", obj(vec![("path", s("assessment.md"))])),
            ]),
        ),
    ])
}

/// The landing document's envelope for `confidence`, `band` and `triggers`; a doubt when the
/// band is likely-safe.
fn landing_doc(confidence: u32, band: &str, triggers: &[&str], reason: &str) -> String {
    let triggers: Vec<String> = triggers.iter().map(|t| format!("\"{t}\"")).collect();
    let doubts = if band == "likely-safe" {
        r#"{"statement": "the stub is right", "consequence": "a wrong merge", "resolution": "read it"}"#
    } else {
        ""
    };
    let reason_json = serde_json::to_string(reason).expect("the reason serialises");
    landing_text(&format!(
        "{{\"confidence\": {confidence}, \"band\": \"{band}\", \"hard_triggers\": [{}], \
         \"reason\": {reason_json}, \"doubts\": [{doubts}]}}",
        triggers.join(", ")
    ))
}

/// A complete landing document whose frontmatter holds `envelope`, a JSON object.
fn landing_text(envelope: &str) -> String {
    format!(
        "---\nstatus: complete\nartefact: landing\nquestions: []\nreason: \"\"\nenvelope: \
         {envelope}\n---\n# Landing: x\n\nThe judgement.\n"
    )
}

/// One decision's inputs, owned, with every field a test may change.
#[derive(Clone)]
struct Case {
    config: String,
    components: Vec<String>,
    plan: Vec<u8>,
    merge_base: Option<RevId>,
    facts: Option<Vec<u8>>,
    verdict: Option<Json>,
    verdict_bytes: Option<Vec<u8>>,
    landing: Option<Option<String>>,
    model: Option<String>,
}

impl Case {
    /// The usable case under `judged`, with a landing threshold of 95.
    fn new() -> Self {
        Self::under("judged")
    }

    fn under(mode: &str) -> Self {
        let mut case = Case {
            config: config(mode, 95, "shadow", 90),
            components: vec!["core".to_owned()],
            plan: PLAN.as_bytes().to_vec(),
            merge_base: Some(RevId(MERGE.to_owned())),
            facts: Some(text_of(&facts_tree()).into_bytes()),
            verdict: None,
            verdict_bytes: None,
            landing: Some(Some(landing_doc(
                96,
                "safe",
                &[],
                "the change does what it says",
            ))),
            model: None,
        };
        if mode == "dangerously-auto" {
            case.landing = None;
        }
        case.verdict = Some(case.clean_verdict(mode));
        case
    }

    fn facts_sha(&self) -> String {
        digest(self.facts.as_deref().unwrap_or_default())
    }

    /// A clean verdict bound to the case's inputs under `mode`.
    fn clean_verdict(&self, mode: &str) -> Json {
        obj(vec![
            ("tool", s("mintswarm-landing-floor")),
            ("version", Json::Int(4)),
            (
                "plan",
                obj(vec![
                    ("path", s(PLAN_PATH)),
                    ("sha256", s(&digest(&self.plan))),
                ]),
            ),
            (
                "facts",
                obj(vec![
                    ("path", s(FACTS_PATH)),
                    ("sha256", s(&self.facts_sha())),
                    ("checks", Json::Array(Vec::new())),
                ]),
            ),
            ("components", strings(&["core"])),
            (
                "base",
                obj(vec![("ref", s("origin/master")), ("commit", s(BASE))]),
            ),
            ("head", obj(vec![("ref", s("HEAD")), ("commit", s(HEAD))])),
            ("merge_base", s(MERGE)),
            ("config", s(".mintswarm/config.yaml")),
            ("mode", s(mode)),
            ("verdict", s("clean")),
            ("rules", clean_rules()),
            ("not_evaluated", Json::Array(Vec::new())),
            ("evidence", Json::Array(Vec::new())),
        ])
    }

    fn verdict_set(&mut self, key: &str, value: Json) {
        let verdict = self.verdict.as_ref().expect("a verdict");
        self.verdict = Some(with(verdict, key, value));
    }

    /// The verdict with `name` hit for `reasons`.
    fn hit(&mut self, name: &str, reasons: &[&str]) {
        let rules = RULES
            .iter()
            .map(|r| {
                if *r == name {
                    rule(r, reasons)
                } else {
                    rule(r, &[])
                }
            })
            .collect();
        self.verdict_set("rules", Json::Array(rules));
        self.verdict_set("verdict", s("hit"));
    }

    fn landing(&mut self, text: String) {
        self.landing = Some(Some(text));
    }

    fn run(&self) -> Result<Decided, Unusable> {
        let base = BaseRef {
            reference: "origin/master".to_owned(),
            commit: RevId(BASE.to_owned()),
        };
        let head = BaseRef {
            reference: "HEAD".to_owned(),
            commit: RevId(HEAD.to_owned()),
        };
        let verdict_text = self.verdict.as_ref().map(text_of);
        let verdict = match (&self.verdict_bytes, &verdict_text) {
            (Some(bytes), _) => Input::Bytes(bytes),
            (None, Some(text)) => Input::Bytes(text.as_bytes()),
            (None, None) => Input::Missing,
        };
        let landing = self.landing.as_ref().map(|text| LandingDocument {
            path: LANDING_PATH,
            input: text
                .as_ref()
                .map_or(Input::Missing, |t| Input::Bytes(t.as_bytes())),
            model: self.model.as_deref(),
        });
        decide(&Inputs {
            config: &config_item(&self.config),
            components: &self.components,
            plan_path: PLAN_PATH,
            plan: &self.plan,
            base: &base,
            head: &head,
            merge_base: self.merge_base.as_ref(),
            pr: PR,
            facts_path: FACTS_PATH,
            facts: self.facts.as_deref().map_or(Input::Missing, Input::Bytes),
            verdict,
            landing,
        })
    }

    fn record(&self) -> LandingDecisionRecord {
        self.run().expect("usable input").record().clone()
    }

    fn floor_problems(&self) -> Vec<String> {
        let record = self.record();
        assert_eq!(record.layers.floor.status, LayerStatus::Unusable);
        assert_eq!(record.would_be, Decision::Human);
        record.layers.floor.problems
    }
}

fn refused(case: &Case) -> String {
    case.run().expect_err("unusable input").message().to_owned()
}

// --- the mode matrix -----------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum Floor {
    Clean,
    Hit,
    Unusable,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Judged {
    Above,
    Below,
    UnusableTrigger,
    Authority,
    Unusable,
}

fn matrix_case(mode: &str, floor: Floor, judged: Option<Judged>) -> Case {
    let mut case = Case::under(mode);
    match floor {
        Floor::Clean => {}
        Floor::Hit => case.hit("checks", &["a check failed"]),
        Floor::Unusable => case.verdict = None,
    }
    if let Some(judged) = judged {
        let text = match judged {
            Judged::Above => Some(landing_doc(96, "safe", &[], "fine")),
            Judged::Below => Some(landing_doc(92, "likely-safe", &[], "close")),
            Judged::UnusableTrigger => {
                Some(landing_doc(0, "blocked", &["criterion-not-met"], "broken"))
            }
            Judged::Authority => Some(landing_doc(96, "safe", &["credentials"], "secrets")),
            Judged::Unusable => None,
        };
        case.landing = Some(text);
    }
    case
}

#[test]
fn shadow_and_judged_follow_the_decision_table() {
    let judgements = [
        Judged::Above,
        Judged::Below,
        Judged::UnusableTrigger,
        Judged::Authority,
        Judged::Unusable,
    ];
    for mode in ["shadow", "judged"] {
        for floor in [Floor::Clean, Floor::Hit, Floor::Unusable] {
            for judged in judgements {
                let case = matrix_case(mode, floor, Some(judged));
                let decided = case.run().expect("usable input");
                let record = decided.record();
                let auto = floor == Floor::Clean && judged == Judged::Above;
                let would_be = if auto {
                    Decision::Auto
                } else {
                    Decision::Human
                };
                let effective = if mode == "judged" {
                    would_be
                } else {
                    Decision::Human
                };
                let label = format!("{mode} {floor:?} {judged:?}");
                assert_eq!(record.would_be, would_be, "{label}");
                assert_eq!(record.effective, effective, "{label}");
                assert!(!record.acts, "{label}");
                assert_eq!(record.mode.name(), mode, "{label}");
                let exit = if effective == Decision::Auto {
                    Exit::Clean
                } else {
                    Exit::Hit
                };
                assert_eq!(decided.outcome(), Ok(exit), "{label}");
                let judgement = &record.layers.judgement;
                assert_eq!(judgement.stage, "landing");
                assert_eq!(judgement.path, LANDING_PATH);
                let status = if judged == Judged::Unusable {
                    LayerStatus::Unusable
                } else {
                    LayerStatus::Usable
                };
                assert_eq!(judgement.status, status, "{label}");
            }
        }
    }
}

#[test]
fn dangerously_auto_decides_on_the_floor_alone() {
    for floor in [Floor::Clean, Floor::Hit, Floor::Unusable] {
        let case = matrix_case("dangerously-auto", floor, None);
        let record = case.record();
        let expected = if floor == Floor::Clean {
            Decision::Auto
        } else {
            Decision::Human
        };
        assert_eq!(record.would_be, expected, "{floor:?}");
        assert_eq!(record.effective, expected, "{floor:?}");
        assert!(!record.acts);
        let judgement = &record.layers.judgement;
        assert_eq!(judgement.status, LayerStatus::NotRun);
        assert_eq!(judgement.stage, "landing");
        assert_eq!(judgement.path, "");
        assert_eq!(judgement.sha256, None);
        assert_eq!(judgement.confidence, None);
        assert_eq!(judgement.band, None);
        assert!(judgement.problems.is_empty());
        assert!(judgement.hard_triggers.is_empty());
        assert!(judgement.doubts.is_empty());
        assert!(judgement.reasons.is_empty());
        assert!(record.reasons.contains(&"judgement: not run".to_owned()));
    }
}

#[test]
fn the_modes_refuse_what_they_do_not_run() {
    let mut case = Case::under("human");
    case.verdict = None;
    assert_eq!(refused(&case), HUMAN_REFUSED);
    let mut case = Case::under("dangerously-auto");
    case.landing("x".to_owned());
    assert_eq!(refused(&case), LANDING_REFUSED);
    assert_eq!(
        LANDING_REFUSED,
        "mode dangerously-auto runs no landing stage: --landing and --landing-model are refused"
    );
    let mut case = Case::under("dangerously-auto");
    case.landing = Some(None);
    assert_eq!(refused(&case), LANDING_REFUSED);
    for (mode, name) in [("shadow", Mode::Shadow), ("judged", Mode::Judged)] {
        let mut case = Case::under(mode);
        case.landing = None;
        assert_eq!(refused(&case), landing_required(name));
    }
}

#[test]
fn other_unusable_inputs_are_refused() {
    let mut case = Case::new();
    case.components = vec!["nope".to_owned()];
    assert!(case.run().is_err());
    let mut case = Case::new();
    case.plan = vec![0xff, 0xfe];
    assert_eq!(
        refused(&case),
        format!("cannot read the plan {PLAN_PATH}: it is not UTF-8 at byte 0")
    );
    let mut case = Case::new();
    case.config = "pipeline: [".to_owned();
    assert!(case.run().is_err());
}

#[test]
fn the_mode_and_threshold_are_the_landing_config_s() {
    let mut case = Case::new();
    case.config = config("judged", 97, "human", 90);
    case.verdict = Some(case.clean_verdict("judged"));
    case.landing(landing_doc(95, "safe", &[], "fine"));
    let record = case.record();
    assert_eq!(record.mode, Mode::Judged);
    assert_eq!(record.min_confidence, 97);
    assert_eq!(record.layers.floor.status, LayerStatus::Usable);
    assert_eq!(record.would_be, Decision::Human);
    case.landing(landing_doc(97, "safe", &[], "fine"));
    assert_eq!(case.record().would_be, Decision::Auto);

    let mut case = Case::new();
    case.config = config("human", 95, "judged", 90);
    assert_eq!(refused(&case), HUMAN_REFUSED);

    // A verdict carrying the plan approval's mode does not match the landing mode.
    let mut case = Case::new();
    case.config = config("judged", 95, "shadow", 90);
    case.verdict_set("mode", s("shadow"));
    assert_eq!(
        case.floor_problems(),
        ["the floor verdict's mode does not match the base config"]
    );
}

#[test]
fn the_threshold_edge_is_inclusive() {
    let mut case = Case::new();
    case.config = config("judged", 97, "shadow", 90);
    case.landing(landing_doc(97, "safe", &[], "fine"));
    assert_eq!(case.record().would_be, Decision::Auto);
    case.landing(landing_doc(96, "safe", &[], "fine"));
    let record = case.record();
    assert_eq!(record.would_be, Decision::Human);
    assert!(
        record
            .reasons
            .contains(&"judgement: confidence 96 below min_confidence 97".to_owned())
    );
}

// --- the floor layer -----------------------------------------------------------------------

#[test]
fn a_bound_clean_verdict_makes_a_usable_layer() {
    let record = Case::new().record();
    let floor = &record.layers.floor;
    assert_eq!(floor.status, LayerStatus::Usable);
    assert!(floor.problems.is_empty());
    assert_eq!(floor.path, VERDICT);
    assert_eq!(floor.verdict, Some(Verdict::Clean));
    assert_eq!(floor.rules.len(), RULES.len());
    assert!(floor.sha256.is_some());
    assert_eq!(record.would_be, Decision::Auto);
    assert_eq!(record.effective, Decision::Auto);
}

#[test]
fn a_usable_layer_copies_the_verdict_s_rules_not_evaluated_and_evidence() {
    let mut case = Case::new();
    let mut rules = vec![rule("footprint", &["no footprint"])];
    rules.extend(
        RULES
            .iter()
            .skip(1)
            .filter(|r| !DIFF_RULES.contains(r))
            .map(|r| rule(r, &[])),
    );
    case.verdict_set("rules", Json::Array(rules));
    case.verdict_set("not_evaluated", strings(&DIFF_RULES));
    case.verdict_set("verdict", s("hit"));
    let floor = case.record().layers.floor;
    assert_eq!(floor.status, LayerStatus::Usable);
    assert_eq!(floor.verdict, Some(Verdict::Hit));
    assert_eq!(floor.rules.len(), RULES.len() - DIFF_RULES.len());
    assert_eq!(floor.rules[0].result, Verdict::Hit);
    assert_eq!(floor.rules[0].reasons, ["no footprint"]);
    assert_eq!(floor.not_evaluated, DIFF_RULES);
    assert!(floor.evidence.is_empty());

    let mut case = Case::new();
    case.verdict_set("evidence", strings(&["lines 900 over 500"]));
    let record = case.record();
    assert_eq!(record.layers.floor.evidence, ["lines 900 over 500"]);
    assert_eq!(record.layers.floor.verdict, Some(Verdict::Clean));
    assert_eq!(
        record.would_be,
        Decision::Auto,
        "evidence never makes a hit"
    );
}

#[test]
fn a_missing_or_unreadable_verdict_is_unusable() {
    let mut case = Case::new();
    case.verdict = None;
    assert_eq!(case.floor_problems(), ["the floor verdict is missing"]);
    assert_eq!(case.record().layers.floor.sha256, None);
    let mut case = Case::new();
    case.verdict_bytes = Some(b"{\"tool\": 1, \"tool\": 2}".to_vec());
    assert_eq!(
        case.floor_problems(),
        ["the floor verdict is not strict JSON"]
    );
    assert!(case.record().layers.floor.sha256.is_some());
    let mut case = Case::new();
    case.verdict_bytes = Some(b"{\"a\": NaN}".to_vec());
    assert_eq!(
        case.floor_problems(),
        ["the floor verdict is not strict JSON"]
    );
    let mut case = Case::new();
    case.verdict_bytes = Some(vec![0xff]);
    assert_eq!(
        case.floor_problems(),
        ["the floor verdict is not strict JSON"]
    );
    let mut case = Case::new();
    case.verdict = Some(Json::Array(Vec::new()));
    assert_eq!(
        case.floor_problems(),
        ["the floor verdict is not a JSON object"]
    );
}

#[test]
fn an_unreadable_verdict_is_unusable() {
    let case = Case::new();
    let base = BaseRef {
        reference: "origin/master".to_owned(),
        commit: RevId(BASE.to_owned()),
    };
    let head = BaseRef {
        reference: "HEAD".to_owned(),
        commit: RevId(HEAD.to_owned()),
    };
    let landing = landing_doc(96, "safe", &[], "fine");
    let facts = case.facts.clone().expect("facts");
    let merge = RevId(MERGE.to_owned());
    let decided = decide(&Inputs {
        config: &config_item(&case.config),
        components: &case.components,
        plan_path: PLAN_PATH,
        plan: &case.plan,
        base: &base,
        head: &head,
        merge_base: Some(&merge),
        pr: PR,
        facts_path: FACTS_PATH,
        facts: Input::Bytes(&facts),
        verdict: Input::Unreadable,
        landing: Some(LandingDocument {
            path: LANDING_PATH,
            input: Input::Bytes(landing.as_bytes()),
            model: None,
        }),
    })
    .expect("usable input");
    assert_eq!(
        decided.record().layers.floor.problems,
        ["the floor verdict cannot be read"]
    );
}

#[test]
fn keys_out_of_order_are_unusable() {
    let mut case = Case::new();
    let verdict = case.verdict.clone().expect("a verdict");
    let tool = s("mintswarm-landing-floor");
    case.verdict = Some(with(&without(&verdict, "tool"), "tool", tool));
    assert_eq!(
        case.floor_problems(),
        ["the floor verdict's keys are not landing/floor.py's, in order"]
    );
    case.verdict = Some(without(&verdict, "evidence"));
    assert_eq!(
        case.floor_problems(),
        ["the floor verdict's keys are not landing/floor.py's, in order"]
    );
}

const TOOL_OR_VERSION: &str = "the floor verdict's tool or version is not landing/floor.py's";

#[test]
fn each_binding_has_its_problem() {
    let cases: Vec<(&str, Json, &str)> = vec![
        ("tool", s("mintswarm-plan-floor"), TOOL_OR_VERSION),
        ("version", Json::Bool(true), TOOL_OR_VERSION),
        ("version", Json::Float(4.0), TOOL_OR_VERSION),
        ("version", Json::Int(3), TOOL_OR_VERSION),
        (
            "plan",
            obj(vec![("path", s(PLAN_PATH)), ("sha256", s("0"))]),
            "the floor verdict's plan.sha256 does not match the plan",
        ),
        (
            "facts",
            obj(vec![("path", s(FACTS_PATH)), ("sha256", s("0"))]),
            "the floor verdict's facts.sha256 does not match the facts file",
        ),
        (
            "base",
            obj(vec![("ref", s("origin/master")), ("commit", s(HEAD))]),
            "the floor verdict's base.commit does not match the base",
        ),
        (
            "head",
            obj(vec![("ref", s("HEAD")), ("commit", s(BASE))]),
            "the floor verdict's head.commit does not match the head",
        ),
        (
            "merge_base",
            s(BASE),
            "the floor verdict's merge_base does not match the merge base",
        ),
        (
            "components",
            strings(&["web"]),
            "the floor verdict's components do not match --components",
        ),
        (
            "mode",
            s("shadow"),
            "the floor verdict's mode does not match the base config",
        ),
        (
            "config",
            s("config.yaml"),
            "the floor verdict's config is not .mintswarm/config.yaml",
        ),
    ];
    for (key, value, problem) in cases {
        let mut case = Case::new();
        case.verdict_set(key, value);
        assert_eq!(case.floor_problems(), [problem], "{key}");
    }
}

#[test]
fn components_in_another_order_do_not_match() {
    let mut case = Case::new();
    case.components = vec!["core".to_owned(), "web".to_owned()];
    case.verdict_set("components", strings(&["web", "core"]));
    assert_eq!(
        case.floor_problems(),
        ["the floor verdict's components do not match --components"]
    );
    case.verdict_set("components", strings(&["core", "web"]));
    assert_eq!(case.record().layers.floor.status, LayerStatus::Usable);
}

#[test]
fn an_absent_merge_base_matches_no_verdict() {
    let mut case = Case::new();
    case.merge_base = None;
    assert_eq!(
        case.floor_problems(),
        ["the floor verdict's merge_base does not match the merge base"]
    );
}

#[test]
fn a_missing_facts_file_matches_no_verdict() {
    let mut case = Case::new();
    case.facts = None;
    assert_eq!(
        case.floor_problems(),
        [
            "the floor verdict's facts.sha256 does not match the facts file",
            "the facts file is missing or cannot be read",
        ]
    );
    let record = case.record();
    assert_eq!(record.inputs.facts.sha256, None);
    assert_eq!(record.subject.issue, None);
}

#[test]
fn the_problems_add_up_in_order() {
    let mut case = Case::new();
    case.verdict_set("tool", s("x"));
    case.verdict_set("mode", s("shadow"));
    case.verdict_set("config", s("x"));
    assert_eq!(
        case.floor_problems(),
        [
            TOOL_OR_VERSION,
            "the floor verdict's mode does not match the base config",
            "the floor verdict's config is not .mintswarm/config.yaml",
        ]
    );
}

#[test]
fn malformed_rules_stop_the_later_checks() {
    let malformed = [
        Json::Array(vec![obj(vec![
            ("rule", s("footprint")),
            ("result", s("hit")),
            ("reasons", strings(&[])),
        ])]),
        Json::Array(vec![obj(vec![
            ("rule", s("footprint")),
            ("result", s("clean")),
            ("reasons", strings(&["x"])),
        ])]),
        Json::Array(vec![obj(vec![
            ("result", s("clean")),
            ("rule", s("footprint")),
            ("reasons", strings(&[])),
        ])]),
        Json::Array(vec![obj(vec![
            ("rule", s("footprint")),
            ("result", s("maybe")),
            ("reasons", strings(&[])),
        ])]),
        s("rules"),
    ];
    for rules in malformed {
        let mut case = Case::new();
        case.verdict_set("rules", rules);
        case.verdict_set("not_evaluated", s("not a list"));
        case.verdict_set("verdict", s("hit"));
        assert_eq!(
            case.floor_problems(),
            ["the floor verdict's rules are not well formed"]
        );
    }
}

#[test]
fn a_malformed_not_evaluated_stops_the_later_checks() {
    for skipped in [s("x"), Json::Array(vec![Json::Int(1)])] {
        let mut case = Case::new();
        case.verdict_set("not_evaluated", skipped);
        case.verdict_set("verdict", s("hit"));
        assert_eq!(
            case.floor_problems(),
            ["the floor verdict's not_evaluated is not a list of rule identifiers"]
        );
    }
}

const IDENTIFIERS: &str = "the floor verdict's rule identifiers are not landing/floor.py's, in \
                           order, with none or only the diff rules not evaluated";

#[test]
fn the_rule_identifiers_follow_the_landing_floor() {
    let mut reordered: Vec<Json> = RULES.iter().map(|r| rule(r, &[])).collect();
    reordered.swap(0, 1);
    let missing: Vec<Json> = RULES.iter().skip(1).map(|r| rule(r, &[])).collect();
    let mut plan_rules: Vec<Json> = RULES.iter().map(|r| rule(r, &[])).collect();
    plan_rules.push(rule("issue-sections", &[]));
    for rules in [reordered, missing, plan_rules] {
        let mut case = Case::new();
        case.verdict_set("rules", Json::Array(rules));
        case.verdict_set("verdict", s("hit"));
        assert_eq!(case.floor_problems(), [IDENTIFIERS]);
    }
    // Only the diff rules may be skipped.
    let mut case = Case::new();
    let rules = RULES
        .iter()
        .filter(|r| **r != "checks")
        .map(|r| rule(r, &[]))
        .collect();
    case.verdict_set("rules", Json::Array(rules));
    case.verdict_set("not_evaluated", strings(&["checks"]));
    assert_eq!(case.floor_problems(), [IDENTIFIERS]);
}

#[test]
fn not_evaluated_follows_the_footprint_result() {
    // Diff rules skipped without a footprint hit.
    let mut case = Case::new();
    let rules = RULES
        .iter()
        .filter(|r| !DIFF_RULES.contains(r))
        .map(|r| rule(r, &[]))
        .collect();
    case.verdict_set("rules", Json::Array(rules));
    case.verdict_set("not_evaluated", strings(&DIFF_RULES));
    assert_eq!(
        case.floor_problems(),
        ["the floor verdict's not_evaluated does not follow its footprint result"]
    );
    // A footprint hit with every rule evaluated.
    let mut case = Case::new();
    case.hit("footprint", &["no footprint"]);
    assert_eq!(
        case.floor_problems(),
        ["the floor verdict's not_evaluated does not follow its footprint result"]
    );
}

#[test]
fn the_evidence_is_a_list_of_strings_and_empty_after_a_footprint_hit() {
    for evidence in [s("x"), Json::Array(vec![Json::Int(1)])] {
        let mut case = Case::new();
        case.verdict_set("evidence", evidence);
        assert_eq!(
            case.floor_problems(),
            ["the floor verdict's evidence is not a list of strings"]
        );
    }
    let mut case = Case::new();
    let mut rules = vec![rule("footprint", &["no footprint"])];
    rules.extend(
        RULES
            .iter()
            .skip(1)
            .filter(|r| !DIFF_RULES.contains(r))
            .map(|r| rule(r, &[])),
    );
    case.verdict_set("rules", Json::Array(rules));
    case.verdict_set("not_evaluated", strings(&DIFF_RULES));
    case.verdict_set("verdict", s("hit"));
    case.verdict_set("evidence", strings(&["lines over"]));
    assert_eq!(
        case.floor_problems(),
        ["the floor verdict's evidence is not empty after a footprint hit"]
    );
}

#[test]
fn the_verdict_agrees_with_its_rules() {
    let mut case = Case::new();
    case.verdict_set("verdict", s("hit"));
    assert_eq!(
        case.floor_problems(),
        ["the floor verdict's verdict does not agree with its rules"]
    );
    let mut case = Case::new();
    case.hit("checks", &["red"]);
    case.verdict_set("verdict", s("clean"));
    assert_eq!(
        case.floor_problems(),
        ["the floor verdict's verdict does not agree with its rules"]
    );
}

// --- the facts -----------------------------------------------------------------------------

fn facts_case(facts: &Json) -> Case {
    let mut case = Case::new();
    case.facts = Some(text_of(facts).into_bytes());
    case.verdict = Some(case.clean_verdict("judged"));
    case
}

#[test]
fn each_facts_problem_makes_the_floor_layer_unusable() {
    let tree = facts_tree();
    let cases: Vec<(Json, &str)> = vec![
        (
            with(&tree, "tool", s("x")),
            "the facts file's tool or version is not collect-facts.py's",
        ),
        (
            with(&tree, "version", Json::Bool(true)),
            "the facts file's tool or version is not collect-facts.py's",
        ),
        (
            with(&tree, "version", Json::Int(2)),
            "the facts file's tool or version is not collect-facts.py's",
        ),
        (
            with(&tree, "head", s(BASE)),
            "the facts file's head does not match --head",
        ),
        (
            with(&tree, "base", s(HEAD)),
            "the facts file's base does not match --base",
        ),
        (
            with(&tree, "pr", Json::Int(8)),
            "the facts file's pr does not match --pr",
        ),
        (
            with(&tree, "pr", s("7")),
            "the facts file's pr does not match --pr",
        ),
        (
            with(&tree, "pr", Json::Bool(true)),
            "the facts file's pr does not match --pr",
        ),
    ];
    for (facts, problem) in cases {
        let case = facts_case(&facts);
        assert_eq!(case.floor_problems(), [problem], "{problem}");
        let record = case.record();
        assert_eq!(record.subject.issue, None, "{problem}");
        assert_eq!(record.inputs.approval.approver, None, "{problem}");
        assert!(record.inputs.approval.kickoff_records.is_empty());
        assert!(record.inputs.facts.sha256.is_some());
    }
    let case = facts_case(&with(&with(&tree, "head", s(BASE)), "base", s(HEAD)));
    assert_eq!(
        case.floor_problems(),
        [
            "the facts file's head does not match --head",
            "the facts file's base does not match --base",
        ]
    );
}

#[test]
fn facts_that_are_not_strict_json_or_an_object_are_unusable() {
    for (bytes, problem) in [
        (
            b"{\"a\": 1, \"a\": 2}".to_vec(),
            "the facts file is not strict JSON",
        ),
        (vec![0xff, 0xfe], "the facts file is not strict JSON"),
        (b"[1]".to_vec(), "the facts file is not a JSON object"),
    ] {
        let mut case = Case::new();
        case.facts = Some(bytes);
        case.verdict = Some(case.clean_verdict("judged"));
        assert_eq!(case.floor_problems(), [problem]);
    }
}

#[test]
fn the_facts_problems_follow_the_verdict_s() {
    let mut case = facts_case(&with(&facts_tree(), "pr", Json::Int(9)));
    case.verdict_set("config", s("x"));
    assert_eq!(
        case.floor_problems(),
        [
            "the floor verdict's config is not .mintswarm/config.yaml",
            "the facts file's pr does not match --pr",
        ]
    );
    case.verdict = None;
    assert_eq!(
        case.floor_problems(),
        [
            "the floor verdict is missing",
            "the facts file's pr does not match --pr",
        ]
    );
}

#[test]
fn the_issue_comes_from_usable_facts_only_as_an_integer() {
    assert_eq!(Case::new().record().subject.issue.map(|i| i.0), Some(50));
    for issue in [Json::Bool(true), s("50"), Json::Int(-1)] {
        let case = facts_case(&with(&facts_tree(), "issue", issue));
        assert_eq!(case.record().subject.issue, None);
    }
}

// --- the approval inputs -------------------------------------------------------------------

#[test]
fn the_approval_is_recorded_as_an_input() {
    let approval = Case::new().record().inputs.approval;
    assert_eq!(approval.approver.as_deref(), Some("maintainer"));
    assert_eq!(
        approval.approved_at.as_deref(),
        Some("2026-01-01T00:00:00Z")
    );
    assert_eq!(approval.approval_ref, Some(ApprovalRef::Int(1234)));
    assert_eq!(
        approval.kickoff_records,
        [
            KickoffRecord {
                kind: "decision".into(),
                path: Some("decision.json".into()),
                sha256: Some("d1".into()),
            },
            KickoffRecord {
                kind: "assessment".into(),
                path: Some("assessment.md".into()),
                sha256: None,
            },
        ]
    );
}

#[test]
fn approval_values_of_the_wrong_type_are_null() {
    let approval = obj(vec![
        ("approver", Json::Int(3)),
        ("approved_at", Json::Null),
        ("approval_ref", Json::Bool(true)),
        ("kickoff_floor", obj(vec![("path", Json::Int(1))])),
        ("decision", s("not an object")),
    ]);
    let case = facts_case(&with(&facts_tree(), "approval", approval));
    let inputs = case.record().inputs.approval;
    assert_eq!(inputs.approver, None);
    assert_eq!(inputs.approved_at, None);
    assert_eq!(inputs.approval_ref, None);
    assert_eq!(
        inputs.kickoff_records,
        [KickoffRecord {
            kind: "kickoff_floor".into(),
            path: None,
            sha256: None,
        }]
    );
    let with_ref = obj(vec![("approval_ref", s("https://example/1"))]);
    let case = facts_case(&with(&facts_tree(), "approval", with_ref));
    assert_eq!(
        case.record().inputs.approval.approval_ref,
        Some(ApprovalRef::Text("https://example/1".into()))
    );
    let case = facts_case(&with(&facts_tree(), "approval", s("x")));
    let inputs = case.record().inputs.approval;
    assert_eq!(inputs.approver, None);
    assert!(inputs.kickoff_records.is_empty());
}

#[test]
fn no_branch_reads_the_approval() {
    let case = facts_case(&without(&facts_tree(), "approval"));
    let record = case.record();
    assert_eq!(record.would_be, Decision::Auto);
}

// --- the agents ----------------------------------------------------------------------------

#[test]
fn the_agents_are_the_stage_s_over_the_default() {
    let agents = Case::new().record().agents;
    assert_eq!(agents.implement.model.as_deref(), Some("opus"));
    assert_eq!(agents.implement.harness.as_deref(), Some("claude"));
    assert_eq!(agents.implement.effort.as_deref(), Some("high"));
    assert_eq!(agents.review.model.as_deref(), Some("sonnet"));
    assert_eq!(agents.review.configured_model.as_deref(), Some("sonnet"));
    assert_eq!(agents.review.harness.as_deref(), Some("claude"));
    assert!(!agents.review.model_given && !agents.review.model_differs);
    assert_eq!(agents.landing.model.as_deref(), Some("opus"));
    assert!(!agents.landing.model_given);

    let mut case = Case::new();
    case.model = Some("haiku".to_owned());
    let landing = case.record().agents.landing;
    assert_eq!(landing.model.as_deref(), Some("haiku"));
    assert_eq!(landing.configured_model.as_deref(), Some("opus"));
    assert!(landing.model_given && landing.model_differs);

    case.model = Some("opus".to_owned());
    let landing = case.record().agents.landing;
    assert!(landing.model_given && !landing.model_differs);
}

#[test]
fn a_stage_key_wins_over_the_default_key_by_key() {
    let mut case = Case::new();
    case.config = format!(
        "{}  implement:\n    agent:\n      effort: low\n",
        config("judged", 95, "shadow", 90)
    );
    let implement = case.record().agents.implement;
    assert_eq!(implement.effort.as_deref(), Some("low"));
    assert_eq!(implement.model.as_deref(), Some("opus"));
    assert_eq!(implement.harness.as_deref(), Some("claude"));
}

// --- the reasons ---------------------------------------------------------------------------

#[test]
fn the_reasons_follow_decide_s_order() {
    let record = Case::new().record();
    assert_eq!(
        record.reasons,
        [
            "mode judged: effective is would_be; nothing merges on effective yet",
            "floor: clean, 6 of 6 rules",
            "judgement: safe 96: the change does what it says",
            "would_be: auto",
            "effective: auto",
        ]
    );

    let mut case = Case::under("shadow");
    case.hit("checks", &["lint failed", "test failed"]);
    case.verdict_set("evidence", strings(&["lines 900 over 500"]));
    case.landing(landing_doc(
        0,
        "blocked",
        &["criterion-not-met", "credentials", "not-revertible"],
        "broken",
    ));
    assert_eq!(
        case.record().reasons,
        [
            "mode shadow: every change goes to a human; would_be is recorded for comparison and \
             changes nothing",
            "floor: hit on checks",
            "floor hit checks: lint failed; test failed",
            "floor evidence: lines 900 over 500",
            "judgement: blocked 0: broken",
            "judgement: hard trigger criterion-not-met",
            "judgement: requires the maintainer: credentials, not-revertible",
            "would_be: human",
            "effective: human",
        ]
    );

    let mut case = Case::under("dangerously-auto");
    case.verdict = None;
    assert_eq!(
        case.record().reasons,
        [
            "mode dangerously-auto: no landing stage runs and effective is auto exactly on a \
             clean floor; nothing merges on effective yet",
            "floor: unusable",
            "floor: the floor verdict is missing",
            "judgement: not run",
            "would_be: human",
            "effective: human",
        ]
    );

    let mut case = Case::new();
    case.landing = Some(None);
    let record = case.record();
    assert_eq!(
        record.reasons[2..4],
        [
            "judgement: unusable",
            "judgement: the landing document is missing"
        ]
    );
    assert_eq!(record.layers.judgement.sha256, None);
    case.landing("no envelope".to_owned());
    let record = case.record();
    assert_eq!(record.reasons[2], "judgement: unusable");
    assert!(record.reasons[3].starts_with("judgement: the landing document"));
    assert!(record.layers.judgement.sha256.is_some());

    let mut case = Case::new();
    case.landing(landing_doc(92, "likely-safe", &[], "close"));
    assert_eq!(
        case.record().reasons[2..4],
        [
            "judgement: likely-safe 92: close",
            "judgement: confidence 92 below min_confidence 95",
        ]
    );
}

// --- the record ----------------------------------------------------------------------------

#[test]
fn the_record_binds_the_inputs_and_writes_its_text() {
    let mut case = Case::new();
    case.config = config("dangerously-auto", 95, "shadow", 90);
    case.landing = None;
    case.verdict = Some(case.clean_verdict("dangerously-auto"));
    let decided = case.run().expect("usable input");
    let record = decided.record();
    assert_eq!(record.tool, "mintswarm-landing-decision");
    assert_eq!(record.version, 5);
    assert_eq!(record.approval, "landing");
    assert_eq!(record.subject.pr.0, PR);
    assert_eq!(record.subject.plan.path, PLAN_PATH);
    assert_eq!(record.subject.plan.sha256, digest(PLAN.as_bytes()));
    assert_eq!(record.subject.config.path, ".mintswarm/config.yaml");
    assert_eq!(record.subject.config.commit.0, BASE);
    assert_eq!(record.inputs.facts.path, FACTS_PATH);
    assert_eq!(record.inputs.facts.sha256, Some(case.facts_sha()));
    assert_eq!(decided.warnings().len(), 1);
    let tree = to_json(record).expect("the record converts");
    assert_eq!(decided.text(), to_file_text(&tree, Style::DISK));
    let back: LandingDecisionRecord =
        serde_json::from_str(decided.text()).expect("the text is the record");
    assert_eq!(&back, record);
}

#[test]
fn the_record_carries_a_usable_document_s_safety_verdicts() {
    let usable = landing_doc(96, "safe", &[], "the change does what it says");
    let with_verdicts = |document: &str, reason: &str| {
        document.replacen(
            "\n---\n# Landing",
            &format!(
                "\nsafety_verdicts:\n  - {{subjects: [AGENTS.md, credentials], result: safe, \
                 reason: {reason}}}\n  - {{subjects: [Makefile], result: unsafe, reason: It \
                 skips a gate.}}\n---\n# Landing"
            ),
            1,
        )
    };
    let run = |document: String| {
        let mut case = Case::new();
        case.landing = Some(Some(document));
        case.run().expect("usable input")
    };

    let decided = run(with_verdicts(&usable, "Only wording."));
    let verdicts = &decided.record().layers.judgement.safety_verdicts;
    assert_eq!(verdicts.len(), 2);
    assert_eq!(verdicts[0].subjects, ["AGENTS.md", "credentials"]);
    assert_eq!(verdicts[0].result, SafetyResult::Safe);
    assert_eq!(verdicts[0].reason, "Only wording.");
    assert_eq!(verdicts[1].result, SafetyResult::Unsafe);
    let back: LandingDecisionRecord =
        serde_json::from_str(decided.text()).expect("the text is the record");
    assert_eq!(&back, decided.record());

    // Without verdicts the key is left out, so the record keeps its earlier form.
    assert!(!run(usable.clone()).text().contains("safety_verdicts"));

    // A document whose envelope breaks the rules, or with a blank reason, gives none.
    let unusable = [
        with_verdicts(
            &landing_doc(96, "blocked", &[], "the change does what it says"),
            "Only wording.",
        ),
        with_verdicts(&usable, "\" \""),
    ];
    for document in unusable {
        let decided = run(document);
        let judgement = &decided.record().layers.judgement;
        assert_eq!(judgement.status, LayerStatus::Unusable);
        assert!(judgement.safety_verdicts.is_empty());
        assert!(!decided.text().contains("safety_verdicts"));
    }
}

// --- the steers given after the plan's approval ---------------------------------------------

const ASKED: &str = "https://github.com/acme/widgets/pull/7#issuecomment-1";
const NOTED: &str = "https://github.com/acme/widgets/issues/50#issuecomment-2";
const ELSEWHERE: &str = "https://github.com/acme/widgets/pull/7#issuecomment-9";

/// The facts' entry of the steer at `url`, with `body` when given.
fn steer_entry(url: &str, body: Option<&str>) -> Json {
    let mut entry = vec![
        ("kind", s("pr-comment")),
        ("author", s("maintainer")),
        ("time", s("2026-01-02T00:00:00Z")),
        ("edited_at", Json::Null),
        ("url", s(url)),
        ("via", s("account")),
    ];
    if let Some(body) = body {
        entry.push(("body", s(body)));
        entry.push(("trusted", Json::Bool(true)));
    }
    obj(entry)
}

/// The safe landing document with a verdict of each `(steer, result)`.
fn with_steer_verdicts(document: &str, verdicts: &[(&str, &str)]) -> String {
    let entries: String = verdicts
        .iter()
        .map(|(steer, result)| {
            format!("  - {{steer: \"{steer}\", result: {result}, evidence: \"a.rs:3 does it\"}}\n")
        })
        .collect();
    document.replacen(
        "\n---\n# Landing",
        &format!("\nsteer_verdicts:\n{entries}---\n# Landing"),
        1,
    )
}

/// The usable case under `mode` whose facts list `steers`, with a floor hit naming each when
/// `hit`, and with `verdicts` in its landing document.
fn steered(mode: &str, steers: &[Json], hit: bool, verdicts: &[(&str, &str)]) -> Case {
    let mut case = Case::under(mode);
    let facts = with(&facts_tree(), "steers", Json::Array(steers.to_vec()));
    case.facts = Some(text_of(&facts).into_bytes());
    case.verdict = Some(case.clean_verdict(mode));
    if hit {
        let reasons: Vec<String> = steers.iter().map(|_| "it is a steer".to_owned()).collect();
        let reasons: Vec<&str> = reasons.iter().map(String::as_str).collect();
        case.hit("steers", &reasons);
    }
    if mode != "dangerously-auto" && !verdicts.is_empty() {
        let document = landing_doc(96, "safe", &[], "the change does what it says");
        case.landing(with_steer_verdicts(&document, verdicts));
    }
    case
}

fn two_steers() -> Vec<Json> {
    vec![
        steer_entry(ASKED, Some("Rename it.")),
        steer_entry(NOTED, Some("")),
    ]
}

#[test]
fn followed_steers_alone_are_no_reason_for_a_person() {
    let case = steered(
        "judged",
        &two_steers(),
        true,
        &[(ASKED, "followed"), (NOTED, "followed")],
    );
    let decided = case.run().expect("usable input");
    let record = decided.record();
    assert_eq!(record.would_be, Decision::Auto);
    assert_eq!(record.effective, Decision::Auto);
    // the floor's own result stands as it was read
    assert_eq!(record.layers.floor.verdict, Some(Verdict::Hit));
    let steers = &record.inputs.steers;
    assert_eq!(steers.len(), 2);
    assert_eq!(steers[0].url, ASKED);
    assert_eq!(steers[0].sha256, digest(b"Rename it."));
    assert_eq!(steers[1].sha256, digest(b""));
    assert!(steers.iter().all(|steer| steer.trusted));
    assert!(record.reasons.contains(&format!(
        "steer verdict: followed on {ASKED}: a.rs:3 does it"
    )));
    assert!(
        !record
            .reasons
            .iter()
            .any(|reason| reason.starts_with("steers: "))
    );
    assert!(decided.comment().contains(&format!(
        "- **Steer verdict `followed`:** {}: {}",
        span(ASKED),
        span("a.rs:3 does it")
    )));
    assert!(!decided.comment().contains("Steer not settled"));
    let back: LandingDecisionRecord =
        serde_json::from_str(decided.text()).expect("the text is the record");
    assert_eq!(&back, record);
}

#[test]
fn every_steer_that_is_not_settled_needs_a_person() {
    let one = || vec![steer_entry(ASKED, Some("Rename it."))];
    type Row<'a> = (&'a str, Vec<Json>, bool, Vec<(&'a str, &'a str)>, &'a str);
    let mut cases: Vec<Row<'_>> = Vec::new();
    for hit in [true, false] {
        cases.extend([
            (
                "not followed",
                one(),
                hit,
                vec![(ASKED, "not_followed")],
                "not_followed",
            ),
            (
                "for a person",
                one(),
                hit,
                vec![(ASKED, "for_a_person")],
                "for_a_person",
            ),
            ("no verdict", one(), hit, vec![], "has no followed verdict"),
            (
                "one of two without a verdict",
                two_steers(),
                hit,
                vec![(ASKED, "followed")],
                "has no followed verdict",
            ),
        ]);
        for result in ["followed", "not_followed", "for_a_person"] {
            cases.push((
                "a verdict on another URL",
                one(),
                hit,
                vec![(ASKED, "followed"), (ELSEWHERE, result)],
                "none of the recorded steers",
            ));
        }
    }
    // without a recorded steer at all
    for result in ["followed", "not_followed", "for_a_person"] {
        cases.push((
            "a verdict and no steer",
            Vec::new(),
            false,
            vec![(ELSEWHERE, result)],
            "none of the recorded steers",
        ));
    }
    for (name, steers, hit, verdicts, reason) in cases {
        let case = steered("judged", &steers, hit, &verdicts);
        let decided = case.run().expect("usable input");
        let record = decided.record();
        assert_eq!(record.would_be, Decision::Human, "{name}, hit {hit}");
        assert!(
            record
                .reasons
                .iter()
                .any(|line| line.starts_with("steers: ") && line.contains(reason)),
            "{name}, hit {hit}: {:?}",
            record.reasons
        );
        assert!(
            decided.comment().contains("- **Steer not settled:** "),
            "{name}"
        );
    }
}

#[test]
fn a_steer_without_its_text_in_the_facts_is_not_recorded() {
    let cases = [
        vec![steer_entry(ASKED, None)],
        vec![
            steer_entry(ASKED, Some("Rename it.")),
            steer_entry(NOTED, None),
        ],
    ];
    for steers in cases {
        let case = steered("judged", &steers, true, &[]);
        let decided = case.run().expect("usable input");
        assert!(decided.record().inputs.steers.is_empty());
        assert!(!decided.text().contains("\"steers\": ["));
        assert_eq!(decided.record().would_be, Decision::Human);
        assert!(!decided.comment().contains("Steer not settled"));

        let verdicts = [(ASKED, "followed"), (NOTED, "followed")];
        let case = steered("judged", &steers, true, &verdicts[..steers.len()]);
        assert_eq!(case.record().would_be, Decision::Human);
    }
}

#[test]
fn facts_that_are_not_the_floors_give_no_steer() {
    let mut case = steered("judged", &two_steers(), true, &[]);
    case.verdict_set("facts", obj(vec![("sha256", s("another"))]));
    let record = case.record();
    assert_eq!(record.layers.floor.status, LayerStatus::Unusable);
    assert!(record.inputs.steers.is_empty());
    assert_eq!(record.would_be, Decision::Human);
}

#[test]
fn an_unusable_judgement_settles_no_steer_and_keeps_its_verdicts() {
    let document = landing_doc(96, "blocked", &[], "the change does what it says");
    for (result, reason) in [
        ("followed", "has no followed verdict of a usable judgement"),
        ("not_followed", "is not_followed"),
    ] {
        let mut case = steered("judged", &[steer_entry(ASKED, Some("Do."))], true, &[]);
        case.landing(with_steer_verdicts(&document, &[(ASKED, result)]));
        let record = case.record();
        assert_eq!(record.layers.judgement.status, LayerStatus::Unusable);
        assert_eq!(record.layers.judgement.steer_verdicts.len(), 1);
        assert_eq!(record.would_be, Decision::Human);
        assert!(
            record.reasons.iter().any(|line| line.contains(reason)),
            "{:?}",
            record.reasons
        );
    }
}

#[test]
fn followed_steers_clear_no_other_hit_and_no_low_confidence() {
    let mut case = steered(
        "judged",
        &[steer_entry(ASKED, Some("Do."))],
        true,
        &[(ASKED, "followed")],
    );
    let rules = RULES
        .iter()
        .map(|name| match *name {
            "steers" => rule(name, &["it is a steer"]),
            "checks" => rule(name, &["a check failed"]),
            _ => rule(name, &[]),
        })
        .collect();
    case.verdict_set("rules", Json::Array(rules));
    assert_eq!(case.record().would_be, Decision::Human);

    let mut case = steered("judged", &[steer_entry(ASKED, Some("Do."))], true, &[]);
    let low = landing_doc(90, "likely-safe", &[], "a doubt");
    case.landing(with_steer_verdicts(&low, &[(ASKED, "followed")]));
    assert_eq!(case.record().would_be, Decision::Human);
}

#[test]
fn without_a_landing_stage_a_steer_needs_a_person() {
    let case = steered("dangerously-auto", &two_steers(), true, &[]);
    let record = case.record();
    assert_eq!(record.layers.judgement.status, LayerStatus::NotRun);
    assert_eq!(record.would_be, Decision::Human);
    assert_eq!(record.effective, Decision::Human);
}

// --- the comment ---------------------------------------------------------------------------

#[test]
fn the_heading_follows_the_mode() {
    for (mode, heading) in [
        ("shadow", SHADOW_HEADING),
        ("judged", HEADING),
        ("dangerously-auto", HEADING),
    ] {
        let decided = Case::under(mode).run().expect("usable input");
        let comment = decided.comment();
        assert_eq!(comment.lines().next(), Some(heading), "{mode}");
        assert!(comment.ends_with('\n'));
    }
    assert_eq!(SHADOW_HEADING, "### Shadow record: landing");
    assert_eq!(HEADING, "### Landing decision");
}

#[test]
fn the_comment_reads_as_decision_py_writes_it() {
    let mut case = Case::new();
    case.hit("checks", &["lint failed"]);
    case.model = Some("haiku".to_owned());
    let decided = case.run().expect("usable input");
    let expected = [
        "### Landing decision",
        "",
        "Mode `judged`. This decision changes nothing: the maintainer approves this PR and the \
         bot merges it as before.",
        "",
        &format!("- **PR:** #7, head commit `{HEAD}`, base commit `{BASE}`"),
        "- **Floor:** hit on `checks`",
        "- **Floor hit `checks`:** `lint failed`",
        "- **Confidence:** `Safe · 96` (min_confidence 95), `the change does what it says`",
        "- **Hard triggers:** none",
        "- **Would-be decision:** `human`",
        "- **Effective decision:** `human`",
        "- **Plan approval (input):** approver \
         `maintainer`, approved at `2026-01-01T00:00:00Z`",
        "- **Agents (harness, model, effort):** implement `claude` `opus` `high`; review \
         `claude` `sonnet` `high`; landing `claude` `haiku` (configured `opus`) `high`",
    ]
    .join("\n")
        + "\n";
    assert_eq!(decided.comment(), expected);

    let mut case = Case::under("dangerously-auto");
    let mut rules = vec![rule("footprint", &["no footprint"])];
    rules.extend(
        RULES
            .iter()
            .skip(1)
            .filter(|r| !DIFF_RULES.contains(r))
            .map(|r| rule(r, &[])),
    );
    case.verdict_set("rules", Json::Array(rules));
    case.verdict_set("not_evaluated", strings(&DIFF_RULES));
    case.verdict_set("verdict", s("hit"));
    case.facts = Some(text_of(&without(&facts_tree(), "approval")).into_bytes());
    case.verdict_set(
        "facts",
        obj(vec![
            ("path", s(FACTS_PATH)),
            ("sha256", s(&case.facts_sha())),
            ("checks", Json::Array(Vec::new())),
        ]),
    );
    let comment = case.run().expect("usable input").comment().to_owned();
    let lines: Vec<&str> = comment.lines().collect();
    assert_eq!(
        lines[5..9],
        [
            "- **Floor:** hit on `footprint`",
            "- **Floor hit `footprint`:** `no footprint`",
            "- **Not evaluated:** `size`",
            "- **Judgement:** not run: mode `dangerously-auto` runs no landing stage and decides \
             on the floor.",
        ]
    );
    assert!(comment.contains("approver not known, approved at not known"));

    let mut case = Case::new();
    case.verdict = None;
    case.landing = Some(None);
    let comment = case.run().expect("usable input").comment().to_owned();
    assert!(comment.contains("\n- **Floor:** unusable: the floor verdict is missing\n"));
    assert!(comment.contains(
        "\n- **Confidence:** unusable (min_confidence 95): the landing document is missing\n"
    ));
    assert!(!comment.contains("Hard triggers"));

    let mut case = Case::new();
    case.verdict_set(
        "evidence",
        strings(&["lines 900 over 500", "production 700 over 400"]),
    );
    let comment = case.run().expect("usable input").comment().to_owned();
    assert!(comment.contains(
        "\n- **Floor:** clean, 6 of 6 rules\n- **Floor evidence:** `lines 900 over 500`; \
         `production 700 over 400`\n"
    ));
}

#[test]
fn the_comment_lists_the_landing_authority_triggers() {
    let mut case = Case::new();
    case.landing(landing_doc(
        0,
        "blocked",
        &["inconsistent-inputs", "weakens-safeguard", "not-revertible"],
        "broken",
    ));
    let comment = case.run().expect("usable input").comment().to_owned();
    let confidence = comment
        .lines()
        .find(|l| l.starts_with("- **Confidence:**"))
        .expect("a Confidence row");
    assert!(
        confidence.contains("· requires the maintainer: `weakens-safeguard`, `not-revertible`"),
        "{confidence}"
    );
    assert!(!confidence.contains("inconsistent-inputs"));
    let triggers = comment
        .lines()
        .find(|l| l.starts_with("- **Hard triggers:**"))
        .expect("a Hard triggers row");
    assert_eq!(triggers, "- **Hard triggers:** `inconsistent-inputs`");

    // `undeclared-high` is a plan authority trigger, not a landing one.
    let mut case = Case::new();
    case.landing(landing_doc(96, "safe", &["credentials"], "secrets"));
    let comment = case.run().expect("usable input").comment().to_owned();
    assert!(comment.contains("- **Hard triggers:** none"));
    assert!(comment.contains("requires the maintainer: `credentials`"));
}

#[test]
fn planted_text_never_leaves_a_span() {
    let mut case = Case::under("shadow");
    let mut facts = facts_tree();
    facts = with(
        &facts,
        "approval",
        obj(vec![("approver", s(MARKER)), ("approved_at", s(MARKER))]),
    );
    case.facts = Some(text_of(&facts).into_bytes());
    case.verdict = Some(case.clean_verdict("shadow"));
    case.hit("checks", &[MARKER]);
    case.verdict_set("evidence", strings(&[MARKER]));
    case.model = Some(MARKER.to_owned());
    let doubt = serde_json::to_string(MARKER).expect("serialises");
    // A frontmatter string holds no line break, so the envelope carries the marker on one line.
    let one_line = MARKER.replace('\n', " ");
    let envelope_doubt = serde_json::to_string(&one_line).expect("serialises");
    let text = landing_text(&format!(
        "{{\"confidence\": 85, \"band\": \"likely-safe\", \"hard_triggers\": [], \"reason\": \
         {envelope_doubt}, \"doubts\": [{{\"statement\": {envelope_doubt}, \"consequence\": \
         {envelope_doubt}, \"resolution\": {envelope_doubt}}}]}}"
    ));
    case.landing(text);
    let decided = case.run().expect("usable input");
    let record = decided.record();
    assert_eq!(record.layers.floor.status, LayerStatus::Usable);
    assert_eq!(record.layers.judgement.status, LayerStatus::Usable);
    let comment = decided.comment();
    let spanned = span(MARKER);
    let spanned_doubt = span(&one_line);
    assert!(comment.contains(&spanned));
    assert!(comment.contains(&spanned_doubt));
    let inert = &spanned[1..spanned.len() - 1];
    for line in comment.lines() {
        assert!(!line.starts_with(STEER), "{line}");
        assert!(!line.starts_with("MARK"), "{line}");
        let outside = line.replace(&spanned, "").replace(&spanned_doubt, "");
        assert!(!outside.contains("MARK"), "{line}");
        assert!(!outside.contains(inert), "{line}");
        assert!(!outside.contains(STEER), "{line}");
    }
    assert!(!comment.contains("MARK`ER"));

    // The unusable rows carry only fixed problems.
    let mut case = Case::new();
    case.facts = Some(text_of(&with(&facts_tree(), "head", s(MARKER))).into_bytes());
    case.verdict_bytes = Some(format!("{{\"tool\": {doubt}}}").into_bytes());
    case.landing(format!(
        "# Landing: {MARKER}\n\n```json\n{{\"x\": {doubt}}}\n```\n"
    ));
    let decided = case.run().expect("usable input");
    let record = decided.record();
    assert_eq!(record.layers.floor.status, LayerStatus::Unusable);
    assert_eq!(record.layers.judgement.status, LayerStatus::Unusable);
    let comment = decided.comment();
    assert!(!comment.contains("MARK"), "{comment}");
    assert!(!comment.contains(STEER));
    for reason in &record.reasons {
        assert!(!reason.contains("MARK"), "{reason}");
    }
}
