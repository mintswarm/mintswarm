//! The floors' config variants: every variant in the rejected lists is rejected by
//! `load_repo_config`, and every variant in the accepted lists loads. Each variant is the
//! repository config, changed, and written as pretty JSON.

#![cfg(test)]

use mintswarm_config::{
    DependencyReview, GatesSummary, Mode, ReviewCaps, ReviewClear, Stage, load_repo_config,
};
use serde_json::{Value, json};

const REPO_JSON: &str = include_str!("conformance/repo-config.json");

fn real() -> Value {
    serde_json::from_str(REPO_JSON).expect("repo-config.json is JSON")
}

/// The value at a JSON pointer, which the test expects to exist.
fn at<'a>(config: &'a mut Value, pointer: &str) -> &'a mut Value {
    config
        .pointer_mut(pointer)
        .unwrap_or_else(|| panic!("no {pointer} in the config"))
}

fn object<'a>(config: &'a mut Value, pointer: &str) -> &'a mut serde_json::Map<String, Value> {
    at(config, pointer)
        .as_object_mut()
        .unwrap_or_else(|| panic!("{pointer} is not a mapping"))
}

fn set(config: &mut Value, pointer: &str, key: &str, value: Value) {
    object(config, pointer).insert(key.to_owned(), value);
}

fn remove(config: &mut Value, pointer: &str, key: &str) {
    object(config, pointer).remove(key);
}

/// A variant of the real config, as the self-tests' `as_json` writes it.
fn variant(change: impl FnOnce(&mut Value)) -> String {
    let mut config = real();
    change(&mut config);
    serde_json::to_string_pretty(&config).expect("a JSON value serialises") + "\n"
}

const APPROVAL: &str = "/pipeline/plan/approval";
const LANDING: &str = "/pipeline/landing";

type Change = Box<dyn FnOnce(&mut Value)>;

fn approval_update(key: &'static str, value: Value) -> Change {
    Box::new(move |c| set(c, APPROVAL, key, value))
}

fn landing_update(key: &'static str, value: Value) -> Change {
    Box::new(move |c| set(c, LANDING, key, value))
}

fn factor(value: Value) -> Change {
    Box::new(move |c| set(c, &format!("{LANDING}/footprint"), "lines_factor", value))
}

/// The config as `plan-approval/selftest.py` `old_shape` writes it: the shape before the stage
/// blocks, which the loader refuses at its first old top-level key.
fn old_shape(config: &mut Value) {
    let pipeline = object(config, "/pipeline");
    let mut stages = serde_json::Map::new();
    for name in ["assess", "gates", "landing"] {
        let block = pipeline[name].as_object_mut().expect("a block");
        if let Some(agent) = block.remove("agent") {
            stages.insert(name.to_owned(), agent);
        }
    }
    let default = pipeline.remove("agent").expect("pipeline.agent");
    let design = pipeline.remove("design").expect("pipeline.design");
    let gates = pipeline.remove("gates").expect("pipeline.gates");
    let mut approval = pipeline.remove("plan").expect("pipeline.plan")["approval"].clone();
    approval["non_production"] = pipeline.remove("non_production").expect("non_production");
    pipeline.insert("plan_approval".to_owned(), approval);
    let review = pipeline["review"].as_object_mut().expect("pipeline.review");
    let dependencies = review.remove("dependencies").expect("dependencies");
    pipeline.insert("dependencies".to_owned(), json!({"review": dependencies}));
    for key in ["reviewers", "clear"] {
        let value = pipeline.remove(key).expect("a shared key");
        pipeline["review"][key] = value;
    }
    let top = object(config, "");
    top.insert(
        "agents".to_owned(),
        json!({"default": default, "stages": stages}),
    );
    top.insert("design".to_owned(), design);
    top.insert("gates".to_owned(), gates);
}

/// The `config` variants `plan-approval/selftest.py` `build_commits` builds and the floor rejects:
/// those `check_unusable_input` lists, with `MIN_CONFIDENCE_INVALID`, `SIZE_INVALID` and
/// `REMOVED_LIMIT`.
fn plan_approval_rejected() -> Vec<(&'static str, Change)> {
    vec![
        (
            "no-plan-approval",
            Box::new(|c| remove(c, "/pipeline/plan", "approval")),
        ),
        ("old-shape", Box::new(old_shape)),
        ("unknown-key", approval_update("extra", json!(true))),
        (
            "mode-sometimes",
            approval_update("mode", json!("sometimes")),
        ),
        ("mode-always", approval_update("mode", json!("always"))),
        ("mode-never", approval_update("mode", json!("never"))),
        (
            "limit-negative",
            Box::new(|c| set(c, &format!("{APPROVAL}/limits"), "files", json!(-1))),
        ),
        (
            "limit-true",
            Box::new(|c| set(c, &format!("{APPROVAL}/limits"), "lines", json!(true))),
        ),
        (
            "undefined-component",
            Box::new(|c| {
                at(c, &format!("{APPROVAL}/require_human/components"))
                    .as_array_mut()
                    .expect("a list")
                    .push(json!("nowhere"));
            }),
        ),
        (
            "missing-limit",
            Box::new(|c| remove(c, &format!("{APPROVAL}/limits"), "new_files")),
        ),
        ("min-89", approval_update("min_confidence", json!(89))),
        ("min-101", approval_update("min_confidence", json!(101))),
        ("min-true", approval_update("min_confidence", json!(true))),
        ("min-string", approval_update("min_confidence", json!("95"))),
        (
            "lbc-undefined",
            approval_update("limits_by_component", json!({"nowhere": {"lines": 1}})),
        ),
        (
            "lbc-unknown-key",
            approval_update("limits_by_component", json!({"docs": {"size": 1}})),
        ),
        (
            "lbc-negative",
            approval_update("limits_by_component", json!({"docs": {"lines": -1}})),
        ),
        (
            "lbc-true",
            approval_update("limits_by_component", json!({"docs": {"lines": true}})),
        ),
        (
            "lbc-not-mapping",
            approval_update("limits_by_component", json!({"docs": 5})),
        ),
        (
            "lbc-list",
            approval_update("limits_by_component", json!([])),
        ),
        (
            "non-production-string",
            Box::new(|c| set(c, "/pipeline", "non_production", json!("**/tests/**"))),
        ),
        (
            "non-production-numbers",
            Box::new(|c| set(c, "/pipeline", "non_production", json!([1]))),
        ),
        (
            "limit-new-dependencies",
            Box::new(|c| {
                set(
                    c,
                    &format!("{APPROVAL}/limits"),
                    "new_dependencies",
                    json!(0),
                )
            }),
        ),
        (
            "lbc-new-dependencies",
            approval_update(
                "limits_by_component",
                json!({"docs": {"new_dependencies": 0}}),
            ),
        ),
    ]
}

#[test]
fn plan_approval_selftest_variants_rejected() {
    let variants = plan_approval_rejected();
    // Ten named in `check_unusable_input`, the four of `MIN_CONFIDENCE_INVALID`, the eight of
    // `SIZE_INVALID` and the two of `REMOVED_LIMIT`.
    assert_eq!(variants.len(), 24);
    for (name, change) in variants {
        let text = variant(change);
        let got = load_repo_config(&text);
        assert!(got.is_err(), "{name}: accepted");
    }
}

/// The `config` variants `landing/floor-selftest.py` `build_commits` builds and the floor rejects.
fn landing_rejected() -> Vec<(&'static str, Change)> {
    let footprint = || format!("{LANDING}/footprint");
    vec![
        (
            "no-landing",
            Box::new(|c| remove(c, "/pipeline", "landing")),
        ),
        ("old-shape", Box::new(old_shape)),
        (
            "landing-null",
            Box::new(|c| set(c, "/pipeline", "landing", Value::Null)),
        ),
        (
            "landing-unknown-key",
            landing_update("post_merge_watch", json!(true)),
        ),
        (
            "require-human-unknown-key",
            Box::new(|c| set(c, &format!("{LANDING}/require_human"), "limits", json!([]))),
        ),
        (
            "footprint-unknown-key",
            Box::new(move |c| set(c, &footprint(), "files_factor", json!(2))),
        ),
        ("mode-sometimes", landing_update("mode", json!("sometimes"))),
        ("mode-always", landing_update("mode", json!("always"))),
        ("mode-never", landing_update("mode", json!("never"))),
        ("mode-missing", Box::new(|c| remove(c, LANDING, "mode"))),
        ("factor-0.9", factor(json!(0.9))),
        ("factor-true", factor(json!(true))),
        ("factor-string", factor(json!("1.5"))),
        ("factor-1e400", factor(json!("__RAW__1e400"))),
        ("factor-inf", factor(json!("__RAW__.inf"))),
        (
            "factor-missing",
            Box::new(|c| remove(c, &format!("{LANDING}/footprint"), "lines_factor")),
        ),
        (
            "footprint-missing",
            Box::new(|c| remove(c, LANDING, "footprint")),
        ),
        (
            "undefined-component",
            landing_update("require_human", json!({"components": ["nowhere"]})),
        ),
        (
            "plan-approval-invalid",
            approval_update("mode", json!("sometimes")),
        ),
        (
            "min-confidence-89",
            landing_update("min_confidence", json!(89)),
        ),
        (
            "min-confidence-101",
            landing_update("min_confidence", json!(101)),
        ),
        (
            "min-confidence-true",
            landing_update("min_confidence", json!(true)),
        ),
        (
            "min-confidence-string",
            landing_update("min_confidence", json!("95")),
        ),
        (
            "min-confidence-float",
            landing_update("min_confidence", json!(95.5)),
        ),
    ]
}

#[test]
fn landing_selftest_variants_rejected() {
    let variants = landing_rejected();
    // The 24 rejected `variant(...)` calls of `landing/floor-selftest.py` `build_commits`.
    assert_eq!(variants.len(), 24);
    for (name, change) in variants {
        let mut text = variant(change);
        // As the self-test splices raw text in place of a placeholder string.
        for raw in ["1e400", ".inf"] {
            text = text.replace(&format!("\"__RAW__{raw}\""), raw);
        }
        assert!(!text.contains("__RAW__"), "{name}: placeholder left");
        let got = load_repo_config(&text);
        assert!(got.is_err(), "{name}: accepted");
    }
}

#[test]
fn unusable_input_rejected() {
    for (name, text) in [
        ("not a mapping", "[1, 2]\n"),
        ("does not convert", ".inf\n"),
        ("empty", ""),
    ] {
        assert!(load_repo_config(text).is_err(), "{name}: accepted");
    }
}

/// The variants `plan-approval/selftest.py` `build_commits` builds and the floor accepts.
fn plan_approval_accepted() -> Vec<(&'static str, Change)> {
    vec![
        ("human", approval_update("mode", json!("human"))),
        ("judged", approval_update("mode", json!("judged"))),
        (
            "dangerously-auto",
            approval_update("mode", json!("dangerously-auto")),
        ),
        (
            "landing-dangerously-auto",
            landing_update("mode", json!("dangerously-auto")),
        ),
        (
            "judged-95",
            Box::new(|c| {
                set(c, APPROVAL, "mode", json!("judged"));
                set(c, APPROVAL, "min_confidence", json!(95));
            }),
        ),
        (
            "min-100",
            Box::new(|c| {
                set(c, APPROVAL, "mode", json!("judged"));
                set(c, APPROVAL, "min_confidence", json!(100));
            }),
        ),
        (
            "component-limits",
            approval_update(
                "limits_by_component",
                json!({"docs": {"lines": 400}, "web": {"lines": 500, "files": 12}, "cli": {"lines": 400}}),
            ),
        ),
        (
            "tested",
            Box::new(|c| set(c, "/pipeline/gates", "tests", json!("cargo test"))),
        ),
        (
            "untested",
            Box::new(|c| set(c, "/pipeline/gates", "tests", json!("none"))),
        ),
        (
            "cd-gates",
            Box::new(|c| {
                let run = at(c, "/pipeline/gates/run").as_array_mut().expect("a list");
                run.push(json!({"name": "web-script", "command": "cd ./web && bash x.sh"}));
                run.push(json!({"name": "nested-script", "command": "cd ./web && cd ./apps && bash y.sh"}));
            }),
        ),
        (
            "dropped",
            Box::new(|c| {
                at(c, &format!("{APPROVAL}/require_human/paths"))
                    .as_array_mut()
                    .expect("a list")
                    .retain(|path| path != ".mintswarm/dogfood/github/**");
            }),
        ),
    ]
}

/// Plan approval under `human`, landing under `landing`, with `web` among the landing's
/// require-human components, as `landing/floor-selftest.py` builds `plan-human-<landing>`.
fn plan_human(landing: &'static str) -> Change {
    Box::new(move |c| {
        set(c, APPROVAL, "mode", json!("human"));
        set(c, LANDING, "mode", json!(landing));
        set(
            c,
            &format!("{LANDING}/require_human"),
            "components",
            json!(["web"]),
        );
    })
}

/// The variants `landing/floor-selftest.py` `build_commits` builds and the floor accepts.
fn landing_accepted() -> Vec<(&'static str, Change)> {
    vec![
        ("shadow", landing_update("mode", json!("shadow"))),
        ("human", landing_update("mode", json!("human"))),
        (
            "dangerously-auto",
            landing_update("mode", json!("dangerously-auto")),
        ),
        ("plan-human-shadow", plan_human("shadow")),
        ("plan-human-judged", plan_human("judged")),
        ("factor-1.15", factor(json!(1.15))),
        ("factor-1", factor(json!(1))),
        (
            "rh-web",
            landing_update("require_human", json!({"components": ["web"]})),
        ),
        ("no-rh", landing_update("require_human", json!({}))),
        (
            "min-confidence-90",
            landing_update("min_confidence", json!(90)),
        ),
        (
            "min-confidence-100",
            landing_update("min_confidence", json!(100)),
        ),
    ]
}

#[test]
fn selftest_accepted_variants_load() {
    let variants = plan_approval_accepted()
        .into_iter()
        .chain(landing_accepted());
    for (name, change) in variants {
        let text = variant(change);
        if let Err(error) = load_repo_config(&text) {
            panic!("{name}: rejected: {error}");
        }
    }
    let config = load_repo_config(&variant(factor(json!(1.15)))).expect("factor-1.15 loads");
    assert_eq!(config.landing().lines_factor, 1.15);
    let config = load_repo_config(&variant(approval_update(
        "limits_by_component",
        json!({"docs": {"lines": 400}, "web": {"lines": 500, "files": 12}, "cli": {"lines": 400}}),
    )))
    .expect("component-limits loads");
    assert_eq!(
        config.plan_approval().limits_by_component["docs"].lines,
        Some(400)
    );
    assert_eq!(
        config.plan_approval().limits_by_component["web"].files,
        Some(12)
    );
}

#[test]
fn unknown_key_names_path() {
    let cases: Vec<(&str, Change)> = vec![
        ("extra", Box::new(|c| set(c, "", "extra", json!(1)))),
        (
            "tracker.kinds.design.extra",
            Box::new(|c| set(c, "/tracker/kinds/design", "extra", json!("x"))),
        ),
        (
            "components.domain.extra",
            Box::new(|c| set(c, "/components/domain", "extra", json!("x"))),
        ),
        (
            "pipeline.plan.approval.extra",
            approval_update("extra", json!(true)),
        ),
        (
            "pipeline.plan.approval.limits_by_component.docs.size",
            approval_update("limits_by_component", json!({"docs": {"size": 1}})),
        ),
        (
            "pipeline.landing.footprint.files_factor",
            Box::new(|c| set(c, &format!("{LANDING}/footprint"), "files_factor", json!(2))),
        ),
        (
            "pipeline.implment",
            Box::new(|c| {
                set(
                    c,
                    "/pipeline",
                    "implment",
                    json!({"agent": {"model": "sonnet"}}),
                )
            }),
        ),
        (
            "pipeline.gates.run[0].nme",
            Box::new(|c| set(c, "/pipeline/gates/run/0", "nme", json!("x"))),
        ),
        (
            "pipeline.gates.report.converters.x.extra",
            Box::new(|c| {
                set(
                    c,
                    "/pipeline/gates/report",
                    "converters",
                    json!({"x": {"command": ["x"], "extension": "x", "extra": 1}}),
                );
            }),
        ),
    ];
    for (path, change) in cases {
        let error = load_repo_config(&variant(change)).expect_err(path);
        assert_eq!(error.path(), path, "{error}");
        assert_eq!(error.to_string(), format!("{path}: unknown key"));
    }
}

#[test]
fn gates_summary_values() {
    let summary = |value: Option<Value>| {
        load_repo_config(&variant(|c| {
            if let Some(value) = value {
                set(c, "/pipeline/gates", "summary", value);
            }
        }))
    };
    let off = summary(None).expect("absent loads");
    assert_eq!(off.gates_summary(), GatesSummary::Off);
    let agent = summary(Some(json!("agent"))).expect("agent loads");
    assert_eq!(agent.gates_summary(), GatesSummary::Agent);
    let off = summary(Some(json!("off"))).expect("off loads");
    assert_eq!(off.gates_summary(), GatesSummary::Off);
    let null = summary(Some(Value::Null)).expect("null loads as absent");
    assert_eq!(null.gates_summary(), GatesSummary::Off);
    let text = SUMMARY_ON.replace("summary: on", "summary:");
    let empty = load_repo_config(&text).expect("summary with no value loads");
    assert_eq!(empty.gates_summary(), GatesSummary::Off);
    for value in [json!("on"), json!(true), json!("Agent"), json!(1)] {
        let error = summary(Some(value.clone())).expect_err("rejected");
        assert_eq!(error.path(), "pipeline.gates.summary", "{value}: {error}");
    }
    let error = load_repo_config(SUMMARY_ON).expect_err("on is a string, not agent or off");
    assert_eq!(error.path(), "pipeline.gates.summary", "{error}");
}

/// `tracker.state`'s accepted and refused values, from the block `master` adds.
#[test]
fn tracker_state_values() {
    let base = || {
        json!({
            "source": "field",
            "field": "msw-state",
            "label": "msw-state:{option}",
            "status": "issue_status",
            "options": [
                {"name": "none"},
                {"name": "queued", "status": "Todo"},
                {"name": "blocked", "status": "Todo"},
                {"name": "planning", "status": "In progress"},
                {"name": "awaiting approval", "status": "In review"},
                {"name": "plan approved", "status": "In progress"},
                {"name": "implementing", "status": "In progress"},
                {"name": "in review", "status": "In review"},
                {"name": "awaiting merge", "status": "In review"},
                {"name": "escalated", "status": "In review"},
                {"name": "done", "status": "Done"},
            ],
        })
    };
    let state = |change: &dyn Fn(&mut Value)| {
        let mut state = base();
        change(&mut state);
        load_repo_config(&variant(|c| set(c, "/tracker", "state", state)))
    };
    state(&|_| {}).expect("the field block, with no field_id, loads");
    state(&|s| {
        s["source"] = json!("labels");
        s["status"] = json!("off");
        s.as_object_mut().expect("a mapping").remove("field");
    })
    .expect("labels mode needs no field");
    let rejected: [(&str, &str, Option<Value>); 10] = [
        ("source", "source", Some(json!("project"))),
        ("source", "source", None),
        ("field", "field", Some(json!(""))),
        ("field", "field", Some(json!("  "))),
        ("field", "field", None),
        ("field_id", "field_id", Some(json!(50325307))),
        ("label", "label", Some(json!("msw-state"))),
        ("label", "label", Some(json!("{option}:{option}"))),
        ("label", "label", Some(json!("msw-state:{value}"))),
        ("status", "status", Some(json!("on"))),
    ];
    for (key, path, value) in rejected {
        let error = state(&|s| match &value {
            Some(value) => s[key] = value.clone(),
            None => drop(s.as_object_mut().expect("a mapping").remove(key)),
        })
        .expect_err("rejected");
        assert_eq!(
            error.path(),
            format!("tracker.state.{path}"),
            "{key} {value:?}: {error}"
        );
    }
    let error = state(&|s| s["colour"] = json!("ededed")).expect_err("unknown key");
    assert_eq!(error.path(), "tracker.state.colour", "{error}");
    let error = load_repo_config(&variant(|c| set(c, "/tracker", "state", json!("field"))))
        .expect_err("not a mapping");
    assert_eq!(error.path(), "tracker.state", "{error}");
}

const TRACKER_STATE_JSON: &str = include_str!("conformance/tracker-state.json");

/// The shared `tracker.state` conformance cases: an accepted block loads, and a rejected one fails
/// at its `path`.
#[test]
fn tracker_state_conformance_cases_load_or_fail_at_their_path() {
    let cases: Value =
        serde_json::from_str(TRACKER_STATE_JSON).expect("tracker-state.json is JSON");
    let cases = cases["cases"].as_array().expect("a list of cases");
    assert!(!cases.is_empty());
    for case in cases {
        let name = case["name"].as_str().expect("a case name");
        let block = case["state"].clone();
        let loaded = load_repo_config(&variant(|c| set(c, "/tracker", "state", block)));
        match case
            .get("path")
            .map(|path| path.as_str().expect("a string path"))
        {
            None => {
                loaded.unwrap_or_else(|error| panic!("{name}: {error}"));
            }
            Some(path) => {
                let error = loaded.expect_err(name);
                assert_eq!(error.path(), path, "{name}: {error}");
            }
        }
    }
}

/// `tracker.plan_verdict`, `tracker.decomp_verdict` and `tracker.short_title`: `tracker.state`'s
/// rules without `status`, and no `field_id`.
#[test]
fn tracker_verdict_values() {
    for (key, field) in [
        ("plan_verdict", "msw-plan"),
        ("decomp_verdict", "msw-decomp"),
        ("short_title", "msw-short-title"),
    ] {
        let base = || {
            json!({
                "source": "field",
                "field": field,
                "label": format!("{field}:{{option}}"),
            })
        };
        let block = |change: &dyn Fn(&mut Value)| {
            let mut block = base();
            change(&mut block);
            load_repo_config(&variant(|c| set(c, "/tracker", key, block)))
        };
        block(&|_| {}).expect("the field block loads");
        block(&|b| b["source"] = json!("labels")).expect("a labels block with a field loads");
        block(&|b| {
            b["source"] = json!("labels");
            b.as_object_mut().expect("a mapping").remove("field");
        })
        .expect("labels mode needs no field");
        let rejected: [(&str, Option<Value>); 11] = [
            ("source", Some(json!("project"))),
            ("source", None),
            ("field", Some(json!(""))),
            ("field", Some(json!("  "))),
            ("field", None),
            ("label", Some(json!("msw-plan"))),
            ("label", Some(json!("{option}:{option}"))),
            ("label", Some(json!(format!("{field}:{{value}}")))),
            ("label", None),
            ("status", Some(json!("off"))),
            ("field_id", Some(json!(50375240))),
        ];
        for (name, value) in rejected {
            let error = block(&|b| match &value {
                Some(value) => b[name] = value.clone(),
                None => drop(b.as_object_mut().expect("a mapping").remove(name)),
            })
            .expect_err("rejected");
            assert_eq!(
                error.path(),
                format!("tracker.{key}.{name}"),
                "{key} {name} {value:?}: {error}"
            );
        }
        let error = load_repo_config(&variant(|c| set(c, "/tracker", key, json!("field"))))
            .expect_err("not a mapping");
        assert_eq!(error.path(), format!("tracker.{key}"), "{error}");
    }
}

/// A config with `summary: on`, which yq reads as the string "on" (YAML 1.2), not a bool.
const SUMMARY_ON: &str = "components: {}\npipeline:\n  plan:\n    approval:\n      mode: human\n      limits: {files: 1, lines: 1, new_files: 1}\n  plan-review: { max_rounds: 3 }\n  design-review: { max_rounds: 3 }\n  decomposition-review: { max_rounds: 3 }\n  review: { max_rounds: 5 }\n  landing:\n    mode: human\n    footprint: {lines_factor: 1}\n  gates:\n    summary: on\n";

/// The stages that run review rounds, each with a required `max_rounds`.
const REVIEW_STAGES: [Stage; 4] = [
    Stage::PlanReview,
    Stage::DesignReview,
    Stage::DecompositionReview,
    Stage::Review,
];

/// Each review cap is an integer from 1 to `u32::MAX`, refused at its own path otherwise.
#[test]
fn max_rounds_values() {
    for stage in REVIEW_STAGES {
        let name = stage.name();
        let path = format!("pipeline.{name}.max_rounds");
        for value in [
            json!(0),
            json!(-1),
            json!(true),
            json!("3"),
            json!(1.5),
            Value::Null,
            json!(u64::from(u32::MAX) + 1),
        ] {
            let error = load_repo_config(&variant(|c| {
                set(c, &format!("/pipeline/{name}"), "max_rounds", value.clone());
            }))
            .expect_err(&path);
            assert_eq!(error.path(), path, "{value}: {error}");
        }
        let highest = variant(|c| {
            set(
                c,
                &format!("/pipeline/{name}"),
                "max_rounds",
                json!(u32::MAX),
            );
        });
        load_repo_config(&highest).unwrap_or_else(|e| panic!("{path}: u32::MAX: {e}"));
        let missing: [(&str, Change); 3] = [
            (
                "an absent key",
                Box::new(move |c| remove(c, &format!("/pipeline/{name}"), "max_rounds")),
            ),
            (
                "a null block",
                Box::new(move |c| set(c, "/pipeline", name, Value::Null)),
            ),
            (
                "an absent block",
                Box::new(move |c| remove(c, "/pipeline", name)),
            ),
        ];
        for (case, change) in missing {
            let error = load_repo_config(&variant(change)).expect_err(case);
            assert_eq!(error.to_string(), format!("{path}: is missing"), "{case}");
        }
    }
    let config = load_repo_config(&variant(|_| {})).expect("the real config loads");
    assert_eq!(
        config.review_caps(),
        ReviewCaps {
            plan: 3,
            design: 3,
            decomposition: 3,
            code: 5,
        }
    );
}

/// Each cap is read from its own stage's block.
#[test]
fn review_caps_come_from_their_blocks() {
    let config = load_repo_config(&variant(|c| {
        for (stage, cap) in REVIEW_STAGES.into_iter().zip([11, 12, 13, 14]) {
            set(
                c,
                &format!("/pipeline/{}", stage.name()),
                "max_rounds",
                json!(cap),
            );
        }
    }))
    .expect("four different caps load");
    assert_eq!(
        config.review_caps(),
        ReviewCaps {
            plan: 11,
            design: 12,
            decomposition: 13,
            code: 14,
        }
    );
}

/// `pipeline.clear` as the readiness check's `review_config` accepts it: blocker, major,
/// minor or nit, and major when absent.
#[test]
fn review_clear_values() {
    let clear = |value: Option<Value>| {
        load_repo_config(&variant(|c| match value {
            Some(value) => set(c, "/pipeline", "clear", value),
            None => remove(c, "/pipeline", "clear"),
        }))
    };
    for (name, expected) in [
        ("blocker", ReviewClear::Blocker),
        ("major", ReviewClear::Major),
        ("minor", ReviewClear::Minor),
        ("nit", ReviewClear::Nit),
    ] {
        let config = clear(Some(json!(name))).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(config.review_clear(), expected, "{name}");
    }
    let absent = clear(None).expect("absent loads");
    assert_eq!(absent.review_clear(), ReviewClear::Major);
    let null = clear(Some(Value::Null)).expect("null loads as absent");
    assert_eq!(null.review_clear(), ReviewClear::Major);
    for value in [
        json!("trivial"),
        json!("Nit"),
        json!(""),
        json!(1),
        json!(true),
    ] {
        let error = clear(Some(value.clone())).expect_err("rejected");
        assert_eq!(error.path(), "pipeline.clear", "{value}: {error}");
    }
}

#[test]
fn dependencies_and_report_rejected() {
    let cases: Vec<(&str, Change)> = vec![
        (
            "pipeline.review.dependencies",
            Box::new(|c| set(c, "/pipeline/review", "dependencies", json!("sometimes"))),
        ),
        (
            "pipeline.gates.report.converters.ctrf",
            Box::new(|c| {
                set(
                    c,
                    "/pipeline/gates/report",
                    "converters",
                    json!({"ctrf": {"command": ["x"], "extension": "json"}}),
                );
            }),
        ),
        (
            "pipeline.gates.report.converters.sarif.extension",
            Box::new(|c| {
                set(
                    c,
                    "/pipeline/gates/report",
                    "converters",
                    json!({"sarif": {"command": ["x"], "extension": "x.y"}}),
                );
            }),
        ),
    ];
    for (path, change) in cases {
        let error = load_repo_config(&variant(change)).expect_err(path);
        assert_eq!(error.path(), path, "{error}");
    }
}

/// The top-level keys the stage settings left are unknown keys.
#[test]
fn old_top_level_keys_are_unknown() {
    // A whole config in the old shape fails at its first old key, before `pipeline` is read.
    let error = load_repo_config(&variant(old_shape)).expect_err("the old shape");
    assert_eq!(error.to_string(), "agents: unknown key");
    for key in ["agents", "gates", "design"] {
        let error = load_repo_config(&variant(|c| set(c, "", key, json!({})))).expect_err(key);
        assert_eq!(error.path(), key, "{error}");
        assert_eq!(error.to_string(), format!("{key}: unknown key"));
    }
}

/// Every `pipeline` key is a shared key or a stage; the old `pipeline` keys are neither.
#[test]
fn pipeline_keys_are_shared_or_stages() {
    for key in ["bogus", "plan_approval", "dependencies"] {
        let error =
            load_repo_config(&variant(|c| set(c, "/pipeline", key, json!({})))).expect_err(key);
        assert_eq!(error.path(), format!("pipeline.{key}"), "{error}");
        assert_eq!(error.to_string(), format!("pipeline.{key}: unknown key"));
    }
}

/// Without `pipeline.plan.approval`, however it is missing, the config is refused there.
#[test]
fn plan_approval_is_required() {
    let cases: Vec<(&str, Change)> = vec![
        ("no pipeline", Box::new(|c| remove(c, "", "pipeline"))),
        (
            "no plan block",
            Box::new(|c| remove(c, "/pipeline", "plan")),
        ),
        (
            "a null plan block",
            Box::new(|c| set(c, "/pipeline", "plan", Value::Null)),
        ),
        (
            "a plan block without approval",
            Box::new(|c| set(c, "/pipeline", "plan", json!({}))),
        ),
    ];
    for (name, change) in cases {
        let error = load_repo_config(&variant(change)).expect_err(name);
        assert_eq!(
            error.to_string(),
            "pipeline.plan.approval: is missing",
            "{name}"
        );
    }
}

/// The block `pipeline.<stage>`, created empty when the config has none.
fn block(config: &mut Value, stage: Stage) -> &mut serde_json::Map<String, Value> {
    object(config, "/pipeline")
        .entry(stage.name())
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .unwrap_or_else(|| panic!("pipeline.{} is not a mapping", stage.name()))
}

/// Each block allows `agent` and its stage's own keys, and refuses any other key at its path.
#[test]
fn stage_blocks_allow_agent_and_their_keys() {
    for stage in Stage::ALL {
        let name = stage.name();
        let agent = variant(|c| {
            block(c, stage).insert("agent".to_owned(), json!({"model": "haiku"}));
        });
        if let Err(error) = load_repo_config(&agent) {
            panic!("pipeline.{name}.agent: rejected: {error}");
        }
        let extra = variant(|c| {
            block(c, stage).insert("extra".to_owned(), json!(1));
        });
        let error = load_repo_config(&extra).expect_err(name);
        assert_eq!(
            error.to_string(),
            format!("pipeline.{name}.extra: unknown key")
        );
    }
    // The live config sets each block's own keys: design, plan, gates, review and landing.
    let config = load_repo_config(&variant(|_| {})).expect("the real config loads");
    assert_eq!(
        config.value()["pipeline"]["design"]["store"],
        json!("issue_artifacts")
    );
    assert_eq!(config.dependency_review(), DependencyReview::Agent);
    for stage in [
        Stage::Analyse,
        Stage::Decompose,
        Stage::Implement,
        Stage::Address,
    ] {
        let name = stage.name();
        let store = variant(|c| {
            block(c, stage).insert("store".to_owned(), json!("issue_artifacts"));
        });
        let error = load_repo_config(&store).expect_err(name);
        assert_eq!(
            error.to_string(),
            format!("pipeline.{name}.store: unknown key")
        );
    }
}

/// A null stage block is an empty block that is present.
#[test]
fn null_stage_block_is_empty() {
    for stage in [Stage::Analyse, Stage::Design, Stage::Assess] {
        let text = variant(|c| set(c, "/pipeline", stage.name(), Value::Null));
        if let Err(error) = load_repo_config(&text) {
            panic!("pipeline.{}: null: rejected: {error}", stage.name());
        }
    }
    let null_gates = load_repo_config(&variant(|c| set(c, "/pipeline", "gates", Value::Null)))
        .expect("a null gates block loads");
    assert!(null_gates.gates().is_empty());
    assert!(null_gates.formatters().is_empty());
    assert!(null_gates.run_all().is_empty());
    assert_eq!(null_gates.gates_summary(), GatesSummary::Off);
    // A present review block needs max_rounds, null included.
    let error = load_repo_config(&variant(|c| set(c, "/pipeline", "review", Value::Null)))
        .expect_err("a null review block");
    assert_eq!(error.to_string(), "pipeline.review.max_rounds: is missing");
}

/// A stage block that is neither a mapping nor null is refused at its path.
#[test]
fn non_mapping_stage_block_is_refused() {
    for (name, value) in [
        ("gates", json!(3)),
        ("assess", json!([])),
        ("plan", json!("x")),
    ] {
        let error = load_repo_config(&variant(|c| set(c, "/pipeline", name, value.clone())))
            .expect_err(name);
        assert_eq!(error.path(), format!("pipeline.{name}"), "{error}");
    }
}

/// `max_rounds` is required in every review block, whatever else the block holds, and an absent
/// block is refused as one without it.
#[test]
fn review_block_needs_max_rounds() {
    for stage in REVIEW_STAGES {
        let name = stage.name();
        let mut blocks = vec![
            None,
            Some(json!({})),
            Some(json!({"agent": {"model": "haiku"}})),
        ];
        if stage == Stage::Review {
            blocks.push(Some(json!({"dependencies": "agent"})));
        }
        for block in blocks {
            let error = load_repo_config(&variant(|c| match &block {
                Some(block) => set(c, "/pipeline", name, block.clone()),
                None => remove(c, "/pipeline", name),
            }))
            .expect_err("a review block without max_rounds");
            assert_eq!(
                error.to_string(),
                format!("pipeline.{name}.max_rounds: is missing"),
                "{block:?}"
            );
        }
    }
}

/// `pipeline.non_production` as set, the built-in globs when absent, and refused when null or
/// not a list of strings.
#[test]
fn non_production_defaults_to_built_in_globs() {
    let set_to =
        |value: Value| load_repo_config(&variant(|c| set(c, "/pipeline", "non_production", value)));
    let config = set_to(json!(["docs/**"])).expect("a list loads");
    assert_eq!(config.non_production(), ["docs/**"]);
    let live = load_repo_config(&variant(|_| {})).expect("the real config loads");
    assert_eq!(
        live.non_production().last().map(String::as_str),
        Some(".claude/agents/msw-*.md")
    );
    let absent = load_repo_config(&variant(|c| remove(c, "/pipeline", "non_production")))
        .expect("no non_production loads");
    assert_eq!(
        absent.non_production(),
        [
            "**/tests/**",
            "**/*selftest*",
            "**/test_*.py",
            "**/*_test.*",
            "**/*.test.*",
            "**/*.spec.*",
            "**/fixtures/**",
            "**/Cargo.lock",
            "**/pnpm-lock.yaml",
        ]
    );
    for value in [Value::Null, json!("**/tests/**"), json!([1])] {
        let error = set_to(value.clone()).expect_err("rejected");
        assert_eq!(error.path(), "pipeline.non_production", "{value}: {error}");
    }
}

/// Each mode key, as the error path and the warning name it.
const MODE_KEYS: [(&str, &str); 2] = [
    (APPROVAL, "pipeline.plan.approval.mode"),
    (LANDING, "pipeline.landing.mode"),
];

/// Each key accepts exactly `human`, `shadow`, `judged` and `dangerously-auto`.
#[test]
fn modes_accept_the_four_names() {
    for (pointer, key) in MODE_KEYS {
        for mode in Mode::ALL {
            let config =
                load_repo_config(&variant(|c| set(c, pointer, "mode", json!(mode.name()))))
                    .unwrap_or_else(|error| panic!("{key} {}: {error}", mode.name()));
            let loaded = if pointer == APPROVAL {
                config.plan_approval().mode
            } else {
                config.landing().mode
            };
            assert_eq!(loaded, mode, "{key}");
        }
    }
    let names: Vec<_> = Mode::ALL.into_iter().map(Mode::name).collect();
    assert_eq!(names, ["human", "shadow", "judged", "dangerously-auto"]);
}

/// `always` and `never` are refused, and the error names the mode that replaced each.
#[test]
fn old_mode_names_are_refused_with_their_replacement() {
    for (pointer, key) in MODE_KEYS {
        for (old, new) in [("always", "human"), ("never", "dangerously-auto")] {
            let error =
                load_repo_config(&variant(|c| set(c, pointer, "mode", json!(old)))).expect_err(old);
            assert_eq!(error.path(), key, "{error}");
            assert_eq!(
                error.to_string(),
                format!(
                    "{key}: must be one of human, shadow, judged, dangerously-auto, not \"{old}\"; \
                     {old} is now {new}"
                )
            );
        }
        let error = load_repo_config(&variant(|c| set(c, pointer, "mode", json!("sometimes"))))
            .expect_err("sometimes");
        assert_eq!(
            error.to_string(),
            format!(
                "{key}: must be one of human, shadow, judged, dangerously-auto, not \"sometimes\""
            )
        );
    }
}

/// Loading a config that sets a mode to `dangerously-auto` warns, naming the key.
#[test]
fn dangerously_auto_warns_for_each_key() {
    let warning = |key: &str| {
        let skipped = if key == "pipeline.landing.mode" {
            "landing stage"
        } else {
            "assessment"
        };
        format!(
            "{key} is dangerously-auto: no {skipped} runs, and a clean floor approves without a \
             person"
        )
    };
    let modes = |plan: &str, landing: &str| {
        load_repo_config(&variant(|c| {
            set(c, APPROVAL, "mode", json!(plan));
            set(c, LANDING, "mode", json!(landing));
        }))
        .expect("loads")
        .warnings()
    };
    assert!(modes("shadow", "judged").is_empty());
    assert!(modes("human", "human").is_empty());
    assert_eq!(
        modes("dangerously-auto", "shadow"),
        [warning("pipeline.plan.approval.mode")]
    );
    assert_eq!(
        modes("judged", "dangerously-auto"),
        [warning("pipeline.landing.mode")]
    );
    assert_eq!(
        modes("dangerously-auto", "dangerously-auto"),
        [
            warning("pipeline.plan.approval.mode"),
            warning("pipeline.landing.mode")
        ]
    );
}
