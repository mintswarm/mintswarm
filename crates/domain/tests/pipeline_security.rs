//! The pipeline loader's phase 9: no credential-bearing provider reaches a `command` action,
//! directly, through a sequence's `$in.<name>`, or through `check_verdict`'s flat `with` into its
//! assessment, every chain of a sequence assessment included, a template placeholder there among
//! them, and assessments that call each other followed.
//!
//! No provider of the real provider table bears a credential, so these tests load through
//! [`Driver::standard`] with its phase 9 check swapped for one over a copy of the table that
//! flags `issue` (and, where a test says so, `comment`), leaked to `'static`. The same
//! definitions load through [`Driver::standard`] itself.

#![cfg(test)]

use mintswarm_domain::pipeline::builtins::{PROVIDER_TABLE, ProviderEntry};
use mintswarm_domain::pipeline::load::{
    DocumentSet, Driver, Ir, LoadContext, LoadError, LoadErrorCode, LoadFailure, LoadInput, Phase,
    credentials_under_command,
};
use serde_json::{Value, json};

const FILE: &str = "pipelines/a.yaml";

/// A copy of the provider table with each of `names` flagged credential-bearing.
fn flagging(names: &[&str]) -> &'static [ProviderEntry] {
    let table: Vec<ProviderEntry> = PROVIDER_TABLE
        .iter()
        .map(|entry| ProviderEntry {
            credential_bearing: entry.credential_bearing || names.contains(&entry.name),
            ..*entry
        })
        .collect();
    Box::leak(table.into_boxed_slice())
}

/// The actions every load holds beside a test's own: the agent `w`, which writes a plan, the
/// command `cmd`, which reads an issue as `x`, and the assessment agent `assess`.
fn base_actions() -> Value {
    json!({
        "w": {
            "impl": { "kind": "agent", "agent": "g" },
            "outputs": { "plan": "plan" },
        },
        "cmd": {
            "impl": { "kind": "command", "argv": ["true"], "exit_codes": { "0": "done" } },
            "inputs": { "x": { "kind": "issue", "optional": true } },
        },
        "assess": {
            "impl": { "kind": "agent", "agent": "g" },
            "outputs": { "verdict": "verdict" },
        },
    })
}

/// The one-document project of `actions`, beside [`base_actions`], and `pipelines`.
fn input(actions: Value, pipelines: Value) -> LoadInput {
    let mut all = base_actions();
    for (name, action) in actions.as_object().unwrap() {
        all[name] = action.clone();
    }
    let document = json!({
        "version": 1,
        "agents": { "g": {} },
        "artefacts": { "plan": {} },
        "actions": all,
        "pipelines": pipelines,
    });
    LoadInput {
        project: DocumentSet {
            documents: vec![(FILE.to_owned(), document)],
            listing: [(FILE.to_owned(), "0".repeat(64))].into(),
            contents: Default::default(),
        },
        packs: Vec::new(),
    }
}

fn context() -> LoadContext {
    LoadContext::default()
        .with_tracker_actions(["approve_pr"])
        .with_settings(json!({ "approval": { "x": { "mode": "judged", "threshold": 80 } } }))
}

/// Loads through the standard driver, phase 9 reading a table that flags `flagged`.
fn run_flagging(flagged: &[&str], actions: Value, pipelines: Value) -> Result<Ir, LoadFailure> {
    let mut driver = Driver::standard().without(Phase::SECURITY);
    driver.add_check(
        Phase::SECURITY,
        credentials_under_command(flagging(flagged)),
    );
    driver.run(input(actions, pipelines), &context())
}

/// The errors of a load whose table flags `flagged`, which must stop in phase 9.
fn fails_flagging(flagged: &[&str], actions: Value, pipelines: Value) -> Vec<LoadError> {
    let failure = run_flagging(flagged, actions, pipelines).expect_err("the load fails");
    assert_eq!(failure.phase, Phase::SECURITY, "{failure}");
    assert!(
        failure
            .errors
            .iter()
            .all(|error| error.code == LoadErrorCode::CredentialUnderCommand),
        "{failure}"
    );
    failure.errors
}

/// The call paths of `errors`, in order.
fn paths(errors: &[LoadError]) -> Vec<String> {
    errors
        .iter()
        .map(|error| error.call_path.to_string())
        .collect()
}

/// The load of `actions` and `pipelines` fails phase 9 with `issue` flagged, with one error at
/// each of `at`, and passes with the real table.
fn refused_at(actions: Value, pipelines: Value, at: &[&str]) -> Vec<LoadError> {
    let errors = fails_flagging(&["issue"], actions.clone(), pipelines.clone());
    assert_eq!(paths(&errors), at, "{errors:#?}");
    Driver::standard()
        .run(input(actions, pipelines), &context())
        .unwrap_or_else(|failure| panic!("the real table passes: {failure}"));
    errors
}

/// A pipeline `p` in `in review`, triggered by a Task, running `calls`.
fn only(calls: Value) -> Value {
    json!({ "p": { "trigger": { "issue": { "type": "Task" } }, "state": "in review", "calls": calls } })
}

/// A sequence running `calls` that takes an issue as its input `x`.
fn taking_x(calls: Value) -> Value {
    json!({
        "impl": { "kind": "sequence", "calls": calls },
        "inputs": { "x": { "kind": "issue", "optional": true } },
    })
}

/// A `check_verdict` call of `assessment`, its flat `with` binding `x` to the issue.
fn verdict(assessment: &str) -> Value {
    json!({
        "call": "check_verdict",
        "params": { "assessment": assessment, "mode": "$setting.approval.x.mode" },
        "with": { "x": { "provided": "issue" } },
        "outcome": { "default": [] },
    })
}

#[test]
fn a_provider_bound_directly_to_a_command_fails() {
    let pipelines = only(json!([{ "call": "cmd", "with": { "x": { "provided": "issue" } } }]));
    let errors = refused_at(json!({}), pipelines, &["p/cmd"]);
    assert_eq!(errors[0].entry.as_ref().unwrap().to_string(), "pipeline p");
}

#[test]
fn a_provider_unflagged_or_unbound_passes() {
    let pipelines = only(json!([
        { "call": "cmd", "with": { "x": { "provided": "issue" } } },
    ]));
    run_flagging(&["comment"], json!({}), pipelines).unwrap_or_else(|f| panic!("{f}"));
    run_flagging(&["issue"], json!({}), only(json!([{ "call": "cmd" }])))
        .unwrap_or_else(|f| panic!("{f}"));
}

#[test]
fn a_provider_through_a_sequence_input_fails() {
    let actions = json!({
        "s": taking_x(json!([{ "call": "cmd", "with": { "x": "$in.x" } }])),
        "outer": taking_x(json!([{ "call": "s", "with": { "x": "$in.x" } }])),
    });
    let pipelines = only(json!([
        { "call": "s", "with": { "x": { "provided": "issue" } } },
        { "call": "outer", "with": { "x": { "provided": "issue" } } },
        { "call": "s", "as": "unbound" },
    ]));
    refused_at(actions, pipelines, &["p/s/cmd", "p/outer/s/cmd"]);
}

#[test]
fn a_provider_in_an_own_chain_of_a_sequence_fails() {
    let mut s = taking_x(json!([{ "call": "w" }]));
    s["after"] = json!([{ "call": "cmd", "with": { "x": "$in.x" } }]);
    let pipelines = only(json!([{ "call": "s", "with": { "x": { "provided": "issue" } } }]));
    refused_at(json!({ "s": s }), pipelines, &["p/s/cmd"]);
}

#[test]
fn a_command_assessment_fails_at_the_verdict_call() {
    let mut judge = base_actions()["cmd"].clone();
    judge["outputs"] = json!({ "verdict": "verdict" });
    let pipelines = only(json!([verdict("judge")]));
    let errors = refused_at(json!({ "judge": judge }), pipelines, &["p/check_verdict"]);
    assert!(errors[0].message.contains("`judge`"), "{}", errors[0]);
}

/// A sequence assessment taking `x` and running `calls`, its verdict from `assess`.
fn assessment(calls: Value) -> Value {
    let mut action = taking_x(calls);
    action["outputs"] = json!({ "verdict": { "kind": "verdict", "from": "assess:verdict" } });
    action
}

#[test]
fn a_sequence_assessment_holding_a_command_fails_at_the_verdict_call() {
    let actions = json!({
        "judge": assessment(json!([
            { "call": "cmd", "with": { "x": "$in.x" } },
            { "call": "assess" },
        ])),
    });
    refused_at(
        actions,
        only(json!([verdict("judge")])),
        &["p/check_verdict"],
    );
}

#[test]
fn a_template_into_a_command_in_an_outcome_chain_of_the_assessment_fails() {
    let actions = json!({
        "judge": assessment(json!([
            { "call": "w", "outcome": { "done": [
                { "call": "cmd", "with": { "x": { "template": "{$in.x}" } } },
            ] } },
            { "call": "assess" },
        ])),
    });
    refused_at(
        actions,
        only(json!([verdict("judge")])),
        &["p/check_verdict"],
    );
}

#[test]
fn assessments_that_call_each_other_are_followed() {
    // `judge` runs `inner`, a sequence holding a nested `check_verdict` of `leaf`, a command:
    // the issue reaches `leaf` through two assessments and a sequence.
    let mut leaf = base_actions()["cmd"].clone();
    leaf["outputs"] = json!({ "verdict": "verdict" });
    let nested = json!({
        "call": "check_verdict",
        "params": { "assessment": "leaf", "mode": "$setting.approval.x.mode" },
        "with": { "x": "$in.x" },
        "outcome": { "default": [] },
    });
    let actions = json!({
        "leaf": leaf,
        "inner": taking_x(json!([nested])),
        "judge": assessment(json!([
            { "call": "inner", "with": { "x": "$in.x" } },
            { "call": "assess" },
        ])),
    });
    refused_at(
        actions,
        only(json!([verdict("judge")])),
        &["p/check_verdict"],
    );
}

#[test]
fn t_called_twice_flags_only_the_second() {
    let actions = json!({
        "t": taking_x(json!([{ "call": "cmd", "with": { "x": "$in.x" } }])),
        "judge": assessment(json!([
            { "call": "t" },
            { "call": "t", "as": "again", "with": { "x": "$in.x" } },
            { "call": "assess" },
        ])),
    });
    let errors = refused_at(
        actions,
        only(json!([verdict("judge")])),
        &["p/check_verdict"],
    );
    assert_eq!(errors.len(), 1);
}

#[test]
fn t_called_twice_with_two_providers_raises_two_errors() {
    let actions = json!({
        "t": taking_x(json!([{ "call": "cmd", "with": { "x": "$in.x" } }])),
        "judge": assessment(json!([
            { "call": "t", "with": { "x": { "provided": "issue" } } },
            { "call": "t", "as": "again", "with": { "x": { "provided": "comment" } } },
            { "call": "assess" },
        ])),
    });
    let pipelines = only(json!([{
        "call": "check_verdict",
        "params": { "assessment": "judge", "mode": "$setting.approval.x.mode" },
        "outcome": { "default": [] },
    }]));
    let errors = fails_flagging(&["issue", "comment"], actions, pipelines);
    assert_eq!(paths(&errors), ["p/check_verdict", "p/check_verdict"]);
}

#[test]
fn two_verdict_sites_share_an_assessment() {
    let actions = json!({
        "judge": assessment(json!([
            { "call": "cmd", "with": { "x": "$in.x" } },
            { "call": "assess" },
        ])),
    });
    let mut second = verdict("judge");
    second["as"] = json!("again");
    let pipelines = only(json!([verdict("judge"), second]));
    refused_at(actions, pipelines, &["p/check_verdict", "p/again"]);
}

#[test]
fn a_template_into_a_command_is_refused_before_phase_9() {
    // A template binds only a built-in's input, so phase 4 refuses it at a command call
    // occurrence before phase 9 could follow its placeholder.
    let actions = json!({
        "s": taking_x(json!([{ "call": "cmd", "with": { "x": { "template": "See {$in.x}" } } }])),
    });
    let pipelines = only(json!([{ "call": "s", "with": { "x": { "provided": "issue" } } }]));
    let failure = run_flagging(&["issue"], actions, pipelines).expect_err("the load fails");
    assert_eq!(failure.phase, Phase::TYPECHECK, "{failure}");
    assert_eq!(failure.errors[0].code, LoadErrorCode::KindMismatch);
}
