//! The pipeline loader on `await_event` call sites: an event list that loads and narrows the
//! call's known outcomes, its optional `pr` input bound or not, step-list `timeouts`, and the
//! phase 4 refusals `no_events`, `unknown_event`, `duplicate_event`, `unnamed_event` and
//! `timeout_form`.

#![cfg(test)]

use std::collections::BTreeSet;

use mintswarm_domain::pipeline::CallPath;
use mintswarm_domain::pipeline::load::{
    DocumentSet, Ir, LoadContext, LoadError, LoadFailure, LoadInput, Phase, load,
};
use serde_json::{Value, json};

const FILE: &str = "pipelines/a.yaml";

/// A one-document project, [`FILE`], with the agent `g`, the agent action `mitigate` with an
/// optional `refusal` input, and a Task pipeline `p` in `implementing` running `calls`.
fn definitions(calls: Value) -> DocumentSet {
    let document = json!({
        "version": 1,
        "agents": { "g": {} },
        "actions": {
            "mitigate": {
                "impl": { "kind": "agent", "agent": "g" },
                "inputs": { "refusal": { "kind": "refusal", "optional": true } },
            },
        },
        "pipelines": {
            "p": {
                "trigger": { "issue": { "type": "Task" } },
                "state": "implementing",
                "calls": calls,
            },
        },
    });
    DocumentSet {
        documents: vec![(FILE.to_owned(), document)],
        listing: [(FILE.to_owned(), "0".repeat(64))].into(),
        contents: Default::default(),
    }
}

/// `await_event` on `events`, then `mitigate` reading its `refusal`.
fn reads_refusal(events: Value) -> Value {
    json!([
        await_event(json!({ "params": { "events": events } })),
        { "call": "mitigate", "with": { "refusal": "await_event:refusal" } },
    ])
}

fn run(calls: Value) -> Result<Ir, LoadFailure> {
    load(
        LoadInput {
            project: definitions(calls),
            packs: Vec::new(),
        },
        &LoadContext::default(),
    )
}

/// Loads `calls` through every phase, which must succeed.
fn loads(calls: Value) -> Ir {
    run(calls).unwrap_or_else(|failure| panic!("{failure}"))
}

/// The codes of the errors of a load of `calls`, which must stop in phase 4.
fn phase_4_codes(calls: Value) -> Vec<String> {
    let failure = run(calls).expect_err("the load fails");
    assert_eq!(failure.phase, Phase::TYPECHECK, "{failure}");
    codes(&failure.errors)
}

fn codes(errors: &[LoadError]) -> Vec<String> {
    errors
        .iter()
        .map(|error| error.code.as_str().to_owned())
        .collect()
}

/// The outcome keys of the one routed call at `at`.
fn routed_outcomes(ir: &Ir, at: &str) -> BTreeSet<String> {
    let entries = &ir.routing.calls[&CallPath::parse(at).unwrap()];
    assert_eq!(entries.len(), 1, "{at}: {entries:#?}");
    entries[0]
        .routing
        .outcomes
        .keys()
        .map(ToString::to_string)
        .collect()
}

/// An `await_event` call site with `fields` beside its call.
fn await_event(fields: Value) -> Value {
    let mut site = json!({ "call": "await_event" });
    for (key, value) in fields.as_object().unwrap() {
        site[key] = value.clone();
    }
    site
}

#[test]
fn an_event_list_loads_and_narrows_the_known_outcomes() {
    let ir = loads(json!([await_event(json!({
        "params": { "events": ["checks_passed", "conflict"] },
    }))]));
    assert_eq!(
        routed_outcomes(&ir, "p/await_event"),
        BTreeSet::from(["checks_passed".to_owned(), "conflict".to_owned()])
    );
}

#[test]
fn the_named_events_route_from_the_outcome_map() {
    loads(json!([await_event(json!({
        "params": { "events": ["merged", "closed"] },
        "outcome": { "closed": ["stop"], "default": [] },
    })),]));
}

#[test]
fn the_pr_input_may_be_bound_to_a_pr_ref() {
    loads(json!([
        { "call": "open_draft_pr", "with": { "body": { "template": "A change" } } },
        await_event(json!({
            "params": { "events": ["merged"] },
            "with": { "pr": "open_draft_pr:pr" },
        })),
    ]));
}

#[test]
fn the_pr_input_may_be_left_unbound() {
    loads(json!([await_event(json!({
        "params": { "events": ["merged"] },
    }))]));
}

#[test]
fn step_list_timeouts_load() {
    loads(json!([await_event(json!({
        "params": { "events": ["checks_passed"] },
        "timeouts": [{ "after": "1h", "then": ["escalate"] }],
    }))]));
}

#[test]
fn a_missing_event_list_is_no_events_alone() {
    assert_eq!(
        phase_4_codes(json!([await_event(json!({}))])),
        ["no_events"]
    );
}

#[test]
fn an_empty_event_list_is_no_events() {
    assert_eq!(
        phase_4_codes(json!([await_event(json!({ "params": { "events": [] } }))])),
        ["no_events"]
    );
}

#[test]
fn a_name_outside_the_catalogue_is_unknown_event() {
    assert_eq!(
        phase_4_codes(json!([await_event(json!({
            "params": { "events": ["merged", "nope"] },
        }))])),
        ["unknown_event"]
    );
}

#[test]
fn a_name_given_twice_is_duplicate_event() {
    assert_eq!(
        phase_4_codes(json!([await_event(json!({
            "params": { "events": ["merged", "merged"] },
        }))])),
        ["duplicate_event"]
    );
}

#[test]
fn an_outcome_key_the_call_does_not_name_is_unnamed_event_alone() {
    assert_eq!(
        phase_4_codes(json!([await_event(json!({
            "params": { "events": ["merged"] },
            "outcome": { "approved": ["stop"] },
        }))])),
        ["unnamed_event"]
    );
}

#[test]
fn a_single_timeout_is_timeout_form() {
    assert_eq!(
        phase_4_codes(json!([await_event(json!({
            "params": { "events": ["merged"] },
            "timeout": "1h",
        }))])),
        ["timeout_form"]
    );
}

#[test]
fn an_event_list_given_as_a_string_is_param_form() {
    assert_eq!(
        phase_4_codes(json!([await_event(json!({
            "params": { "events": "merged" },
        }))])),
        ["param_form"]
    );
}

#[test]
fn a_list_elsewhere_stays_param_form_in_phase_3() {
    let failure = run(json!([
        { "call": "add_label", "params": { "label": ["merged"] } },
    ]))
    .expect_err("the load fails");
    assert_eq!(failure.phase, Phase::EXPAND, "{failure}");
    assert_eq!(codes(&failure.errors), ["param_form"]);
}

#[test]
fn a_setting_event_list_is_param_form_alone() {
    assert_eq!(
        phase_4_codes(json!([await_event(json!({
            "params": { "events": "$setting.events" },
        }))])),
        ["param_form"]
    );
}

#[test]
fn a_refusal_read_loads_when_a_named_event_carries_it() {
    loads(reads_refusal(json!(["conflict"])));
    loads(reads_refusal(json!(["merged", "checks_failed"])));
    loads(reads_refusal(json!(["changes_requested"])));
}

#[test]
fn a_refusal_read_is_unproduced_when_no_named_event_carries_it() {
    let failure = run(reads_refusal(json!(["merged", "closed"]))).expect_err("the load fails");
    assert_eq!(failure.phase, Phase::ASSIGNMENT, "{failure}");
    assert_eq!(codes(&failure.errors), ["unproduced_input"]);
}
