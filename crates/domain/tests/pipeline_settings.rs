//! `check_verdict`'s mode and threshold as call-site literals or `$setting.<path>` references:
//! phase 3 carrying a reference through `$param` and refusing it wherever it reaches a text slot,
//! and phase 4 checking each against the context's factory settings and keeping the resolved
//! values per call path and site.

#![cfg(test)]

use mintswarm_domain::pipeline::load::{
    DocumentSet, Driver, Ir, LoadContext, LoadError, LoadFailure, LoadInput, Phase, VerdictCall,
};
use mintswarm_domain::pipeline::{CallPath, SettingRef};
use mintswarm_domain::records::Mode;
use serde_json::{Value, json};

const FILE: &str = "pipelines/a.yaml";

/// The settings every load here uses unless a test says otherwise: the knob `plan`, and a
/// pipeline setting holding a mode.
fn settings() -> Value {
    json!({
        "approval": { "plan": { "mode": "judged", "threshold": 80 } },
        "pipeline": { "landing": { "mode": "shadow" } },
    })
}

/// Loads `actions` and `pipelines`, beside the assessment `assess`, through phase 4 against
/// `settings`.
fn run_with(settings: Value, actions: Value, pipelines: Value) -> Result<Ir, LoadFailure> {
    let mut actions = actions;
    actions["assess"] = json!({
        "impl": { "kind": "agent", "agent": "g" },
        "outputs": { "verdict": "verdict" },
    });
    let document = json!({
        "version": 1,
        "agents": { "g": {} },
        "actions": actions,
        "pipelines": pipelines,
    });
    let project = DocumentSet {
        documents: vec![(FILE.to_owned(), document)],
        listing: [(FILE.to_owned(), "0".repeat(64))].into(),
        contents: Default::default(),
    };
    let context = LoadContext::default()
        .with_tracker_actions(["approve_pr"])
        .with_settings(settings);
    Driver::through(Phase::TYPECHECK).run(
        LoadInput {
            project,
            packs: Vec::new(),
        },
        &context,
    )
}

fn run(actions: Value, pipelines: Value) -> Result<Ir, LoadFailure> {
    run_with(settings(), actions, pipelines)
}

fn loads(actions: Value, pipelines: Value) -> Ir {
    run(actions, pipelines).unwrap_or_else(|failure| panic!("{failure}"))
}

/// The errors of a load that must stop in `phase`.
fn fails_in(phase: Phase, result: Result<Ir, LoadFailure>) -> Vec<LoadError> {
    let failure = result.expect_err("the load fails");
    assert_eq!(failure.phase, phase, "{failure}");
    failure.errors
}

/// A pipeline triggered by a Task, running `calls`.
fn pipeline(calls: Value) -> Value {
    json!({ "trigger": { "issue": { "type": "Task" } }, "calls": calls })
}

/// A `check_verdict` call of `assess` named `name`, with `params` beside its assessment.
fn verdict(name: &str, params: Value) -> Value {
    let mut all = json!({ "assessment": "assess" });
    for (key, value) in params.as_object().unwrap() {
        all[key] = value.clone();
    }
    json!({ "call": "check_verdict", "as": name, "params": all })
}

fn path(text: &str) -> CallPath {
    CallPath::parse(text).unwrap()
}

fn setting(text: &str) -> Option<SettingRef> {
    Some(SettingRef::parse(text).unwrap())
}

/// The verdict call at `at`, the only one there.
fn at<'a>(ir: &'a Ir, at: &str) -> &'a VerdictCall {
    let found: Vec<_> = ir.verdicts.iter().filter(|v| v.path == path(at)).collect();
    assert_eq!(found.len(), 1, "{at}: {:#?}", ir.verdicts);
    found[0]
}

fn mode_of(call: &VerdictCall) -> Option<(Mode, Option<SettingRef>)> {
    call.mode.as_ref().map(|m| (m.value, m.setting.clone()))
}

fn threshold_of(call: &VerdictCall) -> Option<(u32, Option<SettingRef>)> {
    call.threshold
        .as_ref()
        .map(|t| (t.value, t.setting.clone()))
}

#[test]
fn literal_mode_and_threshold_pass_phase_4() {
    let pipelines = json!({
        "p": pipeline(json!([verdict("cv", json!({ "mode": "judged", "threshold": 80 }))])),
    });
    let ir = loads(json!({}), pipelines);
    let call = at(&ir, "p/cv");
    assert_eq!(mode_of(call), Some((Mode::Judged, None)));
    assert_eq!(threshold_of(call), Some((80, None)));
}

#[test]
fn setting_references_to_one_knob_pass_at_two_call_sites() {
    let knob = json!({
        "mode": "$setting.approval.plan.mode",
        "threshold": "$setting.approval.plan.threshold",
    });
    let pipelines = json!({
        "p": pipeline(json!([verdict("first", knob.clone()), verdict("second", knob)])),
    });
    let ir = loads(json!({}), pipelines);
    assert_eq!(ir.verdicts.len(), 2, "{:#?}", ir.verdicts);
    for site in ["p/first", "p/second"] {
        let call = at(&ir, site);
        assert_eq!(
            mode_of(call),
            Some((Mode::Judged, setting("$setting.approval.plan.mode")))
        );
        assert_eq!(
            threshold_of(call),
            Some((80, setting("$setting.approval.plan.threshold")))
        );
    }
}

#[test]
fn a_reference_to_an_absent_path_fails_naming_the_call_path_and_the_path() {
    let pipelines = json!({
        "p": pipeline(json!([
            verdict("first", json!({ "mode": "$setting.approval.missing.mode" })),
            verdict("second", json!({ "threshold": "$setting.approval.other.threshold" })),
        ])),
    });
    let errors = fails_in(Phase::TYPECHECK, run(json!({}), pipelines));
    assert_eq!(errors.len(), 2, "{errors:#?}");
    for (error, (site, setting)) in errors.iter().zip([
        ("p/first", "approval.missing.mode"),
        ("p/second", "approval.other.threshold"),
    ]) {
        assert_eq!(error.code.as_str(), "unknown_setting", "{error}");
        assert_eq!(error.call_path, path(site), "{error}");
        assert!(error.message.contains(setting), "{error}");
    }
}

#[test]
fn a_mode_whose_value_or_literal_is_no_mode_fails_naming_the_call_path() {
    let pipelines = json!({
        "p": pipeline(json!([
            verdict("read", json!({ "mode": "$setting.approval.plan.threshold" })),
            verdict("old", json!({ "mode": "always" })),
        ])),
    });
    let errors = fails_in(Phase::TYPECHECK, run(json!({}), pipelines));
    assert_eq!(errors.len(), 2, "{errors:#?}");
    for error in &errors {
        assert_eq!(error.code.as_str(), "param_type", "{error}");
    }
    let paths: Vec<_> = errors.iter().map(|e| e.call_path.to_string()).collect();
    assert_eq!(paths, ["p/read", "p/old"]);
    assert!(errors[1].message.contains("human"), "{}", errors[1]);
}

#[test]
fn a_mode_referencing_another_settings_path_holding_a_mode_passes() {
    let pipelines = json!({
        "p": pipeline(json!([verdict("cv", json!({ "mode": "$setting.pipeline.landing.mode" }))])),
    });
    let ir = loads(json!({}), pipelines);
    assert_eq!(
        mode_of(at(&ir, "p/cv")),
        Some((Mode::Shadow, setting("$setting.pipeline.landing.mode")))
    );
}

#[test]
fn every_check_verdict_call_site_holds_its_resolved_mode_and_threshold() {
    let actions = json!({
        "w": { "impl": { "kind": "agent", "agent": "g" } },
        "s": {
            "impl": { "kind": "sequence", "calls": [
                verdict("nested", json!({ "mode": "$param.m", "threshold": 60 })),
            ] },
            "params": { "m": { "type": "string" } },
        },
    });
    let mut chained = json!({ "call": "w" });
    chained["after"] = json!([verdict(
        "chained",
        json!({ "mode": "dangerously-auto", "threshold": "$setting.approval.plan.threshold" })
    )]);
    let pipelines = json!({
        "p": pipeline(json!([
            verdict("row", json!({ "mode": "human", "threshold": "90" })),
            { "call": "s", "params": { "m": "$setting.approval.plan.mode" } },
            chained,
            verdict("bare", json!({})),
        ])),
    });
    let ir = loads(actions, pipelines);
    let mut keys: Vec<_> = ir
        .verdicts
        .iter()
        .map(|v| (v.path.to_string(), v.site.as_.clone()))
        .collect();
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), ir.verdicts.len(), "{:#?}", ir.verdicts);
    assert_eq!(ir.verdicts.len(), 4, "{:#?}", ir.verdicts);

    let row = at(&ir, "p/row");
    assert_eq!(mode_of(row), Some((Mode::Human, None)));
    assert_eq!(threshold_of(row), Some((90, None)));

    let nested = at(&ir, "p/s/nested");
    assert_eq!(
        mode_of(nested),
        Some((Mode::Judged, setting("$setting.approval.plan.mode")))
    );
    assert_eq!(threshold_of(nested), Some((60, None)));

    let chained = at(&ir, "p/w/chained");
    assert_eq!(mode_of(chained), Some((Mode::DangerouslyAuto, None)));
    assert_eq!(
        threshold_of(chained),
        Some((80, setting("$setting.approval.plan.threshold")))
    );

    let bare = at(&ir, "p/bare");
    assert_eq!(mode_of(bare), None);
    assert_eq!(threshold_of(bare), None);
}

/// A human action whose `who` is `$param.who`.
fn asking() -> Value {
    json!({
        "impl": { "kind": "human", "who": { "action": "$param.who" }, "prompt": "Look" },
        "params": { "who": { "type": "string" } },
    })
}

#[test]
fn a_setting_given_to_a_who_parameter_fails_phase_3() {
    let actions = json!({ "ask": asking() });
    let pipelines = json!({
        "p": pipeline(json!([{ "call": "ask", "params": { "who": "$setting.approval.plan.mode" } }])),
    });
    let errors = fails_in(Phase::EXPAND, run(actions, pipelines));
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_eq!(errors[0].code.as_str(), "param_form");
    assert_eq!(errors[0].call_path, path("p/ask"));
}

#[test]
fn a_setting_forwarded_to_a_prompt_parameter_fails_phase_3() {
    let actions = json!({
        "ask": {
            "impl": {
                "kind": "human",
                "who": { "action": "approve_pr" },
                "prompt": "Look at {$param.note}",
            },
            "params": { "note": { "type": "string" } },
        },
        "fwd": {
            "impl": { "kind": "sequence", "calls": [
                { "call": "ask", "params": { "note": "$param.n" } },
            ] },
            "params": { "n": { "type": "string" } },
        },
    });
    let pipelines = json!({
        "p": pipeline(json!([{ "call": "fwd", "params": { "n": "$setting.approval.plan.mode" } }])),
    });
    let errors = fails_in(Phase::EXPAND, run(actions, pipelines));
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_eq!(errors[0].code.as_str(), "param_form");
    assert_eq!(errors[0].call_path, path("p/fwd"));
}

#[test]
fn a_self_calling_human_action_given_a_setting_fails_phase_3() {
    let mut ask = asking();
    ask["after"] = json!([{ "call": "ask", "params": { "who": "$setting.x" } }]);
    let actions = json!({ "ask": ask });
    let pipelines = json!({
        "p": pipeline(json!([{ "call": "ask", "params": { "who": "approve_pr" } }])),
    });
    let errors = fails_in(Phase::EXPAND, run(actions, pipelines));
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_eq!(errors[0].code.as_str(), "param_form");
    assert!(errors[0].message.contains("$setting.x"), "{}", errors[0]);
}

#[test]
fn a_setting_at_the_assessment_parameter_fails_as_param_form() {
    let pipelines = json!({
        "p": pipeline(json!([{
            "call": "check_verdict",
            "params": { "assessment": "$setting.approval.plan.mode" },
        }])),
    });
    let errors = fails_in(Phase::TYPECHECK, run(json!({}), pipelines));
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_eq!(errors[0].code.as_str(), "param_form");
    assert_eq!(errors[0].call_path, path("p/check_verdict"));
}

#[test]
fn an_integer_at_a_non_threshold_parameter_fails_phase_3() {
    let actions = json!({ "ask": asking() });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "escalate", "params": { "reason": 3 } },
            { "call": "ask", "params": { "who": 3 } },
            verdict("cv", json!({ "mode": 3, "threshold": -1 })),
        ])),
    });
    let errors = fails_in(Phase::EXPAND, run(actions, pipelines));
    let found: Vec<_> = errors
        .iter()
        .map(|e| (e.code.as_str(), e.call_path.to_string()))
        .collect();
    assert_eq!(
        found,
        [
            ("param_form", "p/escalate".to_owned()),
            ("param_form", "p/ask".to_owned()),
            ("param_form", "p/cv".to_owned()),
            ("param_form", "p/cv".to_owned()),
        ],
        "{errors:#?}"
    );
}

#[test]
fn a_digit_string_threshold_passed_through_param_resolves() {
    let actions = json!({
        "s": {
            "impl": { "kind": "sequence", "calls": [
                verdict("cv", json!({ "threshold": "$param.t" })),
            ] },
            "params": { "t": { "type": "string" } },
        },
    });
    let pipelines = json!({
        "p": pipeline(json!([{ "call": "s", "params": { "t": "75" } }])),
    });
    let ir = loads(actions, pipelines);
    assert_eq!(threshold_of(at(&ir, "p/s/cv")), Some((75, None)));
}

#[test]
fn a_digit_string_read_through_a_setting_path_fails_as_param_type() {
    let settings = json!({ "approval": { "plan": { "mode": "judged", "threshold": "80" } } });
    let pipelines = json!({
        "p": pipeline(json!([verdict(
            "cv",
            json!({ "threshold": "$setting.approval.plan.threshold" })
        )])),
    });
    let errors = fails_in(Phase::TYPECHECK, run_with(settings, json!({}), pipelines));
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_eq!(errors[0].code.as_str(), "param_type");
    assert_eq!(errors[0].call_path, path("p/cv"));
}

/// A human action `ask` whose `after` chain runs `first`, then calls `ask` again giving `again`.
fn self_calling(first: Value, again: Value) -> Value {
    json!({
        "impl": { "kind": "human", "who": { "action": "approve_pr" }, "prompt": "Look" },
        "params": { "m": { "type": "string" } },
        "after": [first, { "call": "ask", "params": { "m": again } }],
    })
}

#[test]
fn a_setting_given_at_a_cut_call_is_checked_against_the_settings() {
    let pipelines = json!({
        "p": pipeline(json!([{ "call": "ask", "params": { "m": "judged" } }])),
    });
    let check = verdict("cv", json!({ "mode": "$param.m" }));
    let absent =
        json!({ "ask": self_calling(check.clone(), json!("$setting.approval.absent.mode")) });
    let errors = fails_in(Phase::TYPECHECK, run(absent, pipelines.clone()));
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_eq!(errors[0].code.as_str(), "unknown_setting");
    assert_eq!(errors[0].call_path, path("p/ask/ask"));
    assert!(
        errors[0].message.contains("approval.absent.mode"),
        "{}",
        errors[0]
    );

    let wrong =
        json!({ "ask": self_calling(check.clone(), json!("$setting.approval.plan.threshold")) });
    let errors = fails_in(Phase::TYPECHECK, run(wrong, pipelines.clone()));
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_eq!(errors[0].code.as_str(), "param_type");
    assert_eq!(errors[0].call_path, path("p/ask/ask"));

    let held = json!({ "ask": self_calling(check.clone(), json!("$setting.approval.plan.mode")) });
    loads(held, pipelines.clone());

    for literal in ["always", "150"] {
        let wrong = json!({ "ask": self_calling(check.clone(), json!(literal)) });
        let errors = fails_in(Phase::TYPECHECK, run(wrong, pipelines.clone()));
        assert_eq!(errors.len(), 1, "{literal}: {errors:#?}");
        assert_eq!(errors[0].code.as_str(), "param_type", "{literal}");
        assert_eq!(errors[0].call_path, path("p/ask/ask"), "{literal}");
    }
    let threshold = verdict("cv", json!({ "threshold": "$param.m" }));
    let wrong = json!({ "ask": self_calling(threshold, json!("150")) });
    let given_80 = json!({
        "p": pipeline(json!([{ "call": "ask", "params": { "m": "80" } }])),
    });
    let errors = fails_in(Phase::TYPECHECK, run(wrong, given_80));
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_eq!(errors[0].code.as_str(), "param_type");
    assert_eq!(errors[0].call_path, path("p/ask/ask"));

    let escalate = json!({ "call": "escalate", "params": { "reason": "$param.m" } });
    let misplaced = json!({ "ask": self_calling(escalate, json!("$setting.approval.plan.mode")) });
    let errors = fails_in(Phase::TYPECHECK, run(misplaced, pipelines));
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_eq!(errors[0].code.as_str(), "param_form");
    assert_eq!(errors[0].call_path, path("p/ask/ask"));
}
