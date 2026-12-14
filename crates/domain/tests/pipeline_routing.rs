//! The pipeline loader's phase 5: exhaustive sequence outcomes, positions only on call sites and
//! their direction, positional controls refused in actions' own chains, a control expression
//! only last, `reset` only before a backward transfer, `do_step` only as an outcome of a human
//! call reached from an `exceeded` chain, no control expression below a trigger's limit chain,
//! and every call occurrence's routing resolved into the routing table.
//!
//! These tests load through `Driver::through(Phase::ROUTING)`, so that later phases never judge
//! them: passing cases such as `a_reset_before_a_restart_backwards_passes` hold unguarded
//! restarts on purpose.

#![cfg(test)]

use std::collections::BTreeSet;

use mintswarm_domain::pipeline::load::{
    DocumentSet, Driver, Ir, LimitLevel, LoadContext, LoadError, LoadFailure, LoadInput, Phase,
    Reach, RouteSource, RoutedCall, SourceFile,
};
use mintswarm_domain::pipeline::{CallPath, Outcome, StatusKey};
use serde_json::{Value, json};

const FILE: &str = "pipelines/a.yaml";

fn context() -> LoadContext {
    LoadContext::default().with_tracker_actions(["approve_pr"])
}

/// A one-document project, [`FILE`], with the agent `g`, the kind `plan`, `actions` and
/// `pipelines`.
fn definitions(actions: Value, pipelines: Value) -> DocumentSet {
    let document = json!({
        "version": 1,
        "agents": { "g": {} },
        "artefacts": { "plan": {} },
        "actions": actions,
        "pipelines": pipelines,
    });
    DocumentSet {
        documents: vec![(FILE.to_owned(), document)],
        listing: [(FILE.to_owned(), "0".repeat(64))].into(),
        contents: Default::default(),
    }
}

/// Loads `actions` and `pipelines` through phase 5.
fn run(actions: Value, pipelines: Value) -> Result<Ir, LoadFailure> {
    Driver::through(Phase::ROUTING).run(
        LoadInput {
            project: definitions(actions, pipelines),
            packs: Vec::new(),
        },
        &context(),
    )
}

/// Loads `actions` and `pipelines`, which must succeed.
fn loads(actions: Value, pipelines: Value) -> Ir {
    run(actions, pipelines).unwrap_or_else(|failure| panic!("{failure}"))
}

/// The errors of a load of `actions` and `pipelines`, which must stop in phase 5, each in
/// [`FILE`].
fn phase_5_errors(actions: Value, pipelines: Value) -> Vec<LoadError> {
    let failure = run(actions, pipelines).expect_err("the load fails");
    assert_eq!(failure.phase, Phase::ROUTING, "{failure}");
    for error in &failure.errors {
        assert_eq!(error.file, SourceFile::project(FILE), "{error}");
    }
    failure.errors
}

/// Each error as `(code, entry, call path)`; two errors with one summary fail the test.
fn summary(errors: &[LoadError]) -> BTreeSet<(String, String, String)> {
    let summaries: BTreeSet<(String, String, String)> = errors
        .iter()
        .map(|error| {
            (
                error.code.as_str().to_owned(),
                error
                    .entry
                    .as_ref()
                    .map(|entry| entry.to_string())
                    .unwrap_or_default(),
                error.call_path.to_string(),
            )
        })
        .collect();
    assert_eq!(summaries.len(), errors.len(), "{errors:#?}");
    summaries
}

fn expected(items: &[(&str, &str, &str)]) -> BTreeSet<(String, String, String)> {
    items
        .iter()
        .map(|(code, entry, path)| ((*code).to_owned(), (*entry).to_owned(), (*path).to_owned()))
        .collect()
}

fn path(text: &str) -> CallPath {
    CallPath::parse(text).unwrap()
}

fn outcome(text: &str) -> Outcome {
    Outcome::parse(text).unwrap()
}

/// A pipeline triggered by a Task, running `calls`.
fn pipeline(calls: Value) -> Value {
    json!({ "trigger": { "issue": { "type": "Task" } }, "calls": calls })
}

/// A pipeline running `calls`, whose trigger's limit chain is `exceeded`.
fn limited(calls: Value, exceeded: Value) -> Value {
    json!({
        "trigger": {
            "issue": { "type": "Task" },
            "limit": { "per": "pr", "group": "g", "max": 1, "exceeded": exceeded },
        },
        "calls": calls,
    })
}

fn sequence(calls: Value) -> Value {
    json!({ "impl": { "kind": "sequence", "calls": calls } })
}

/// An agent action running `g`.
fn agent() -> Value {
    json!({ "impl": { "kind": "agent", "agent": "g" } })
}

/// A human action returning `continue` and `accept`, with its own outcome map `outcome`.
fn human(outcome: Value) -> Value {
    json!({
        "impl": { "kind": "human", "who": { "action": "approve_pr" }, "prompt": "Look" },
        "outcomes": ["continue", "accept"],
        "outcome": outcome,
    })
}

/// A call list whose first site, `w`, guards the restart from its second, `r`, and runs
/// `exceeded` at the bound.
fn guarded(exceeded: Value) -> Value {
    json!([
        { "call": "w", "rounds": [{ "from": "r", "max": 1, "exceeded": exceeded }] },
        { "call": "w", "as": "r", "outcome": { "done": [{ "restart": "w" }] } },
    ])
}

#[test]
fn an_unrouted_sequence_outcome_fails_at_its_call_path() {
    let actions = json!({
        "w": agent(),
        "s": sequence(json!([{ "call": "w", "outcome": { "done": [{ "exit": "x" }] } }])),
    });
    let pipelines = json!({ "p": pipeline(json!([{ "call": "s" }])) });
    let errors = phase_5_errors(actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[("unrouted_outcome", "pipeline p", "p/s")])
    );
    assert!(errors[0].message.contains("`x`"), "{}", errors[0]);
}

#[test]
fn a_default_or_an_empty_chain_routes_a_sequence_outcome() {
    let calls = json!([{ "call": "w", "outcome": { "done": [{ "exit": "x" }] } }]);
    let routes = [
        (
            sequence(calls.clone()),
            json!({ "call": "s", "outcome": { "default": [] } }),
        ),
        (
            sequence(calls.clone()),
            json!({ "call": "s", "outcome": { "x": [] } }),
        ),
        (
            {
                let mut s = sequence(calls);
                s["outcome"] = json!({ "default": ["skip"] });
                s
            },
            json!({ "call": "s" }),
        ),
    ];
    for (s, site) in routes {
        let actions = json!({ "w": agent(), "s": s });
        loads(actions, json!({ "p": pipeline(json!([site])) }));
    }
}

#[test]
fn do_step_outside_a_human_outcome_map_fails() {
    let mut own = agent();
    own["outcome"] = json!({ "done": ["do_step"] });
    let mut status = human(json!({}));
    status["on_status"] = json!({ "failed": ["do_step"] });
    let mut hook = human(json!({}));
    hook["after"] = json!(["do_step"]);
    let actions = json!({ "w": agent(), "own": own, "status": status, "hook": hook });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "w", "outcome": { "done": ["do_step"] } },
            { "call": "own" },
            { "call": "status" },
            { "call": "hook" },
        ])),
        "q": pipeline(guarded(json!(["do_step"]))),
    });
    let errors = phase_5_errors(actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[
            ("misplaced_do_step", "pipeline p", "p/w"),
            ("misplaced_do_step", "action own", "own"),
            ("misplaced_do_step", "action status", "status"),
            ("misplaced_do_step", "action hook", "hook"),
            ("misplaced_do_step", "pipeline q", "q/w"),
        ])
    );
}

#[test]
fn a_human_do_step_outside_an_exceeded_chain_fails() {
    let actions = json!({
        "w": agent(),
        "h": human(json!({ "continue": ["do_step"], "accept": ["skip"] })),
    });
    let pipelines = json!({
        "p": pipeline(json!([{ "call": "h" }])),
        "q": pipeline(guarded(json!(["h"]))),
    });
    let errors = phase_5_errors(actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[("misplaced_do_step", "pipeline p", "p/h")])
    );
    assert!(errors[0].message.contains("`continue`"), "{}", errors[0]);
}

#[test]
fn a_site_written_do_step_on_a_human_call_site_fails_outside_an_exceeded_chain() {
    let actions = json!({ "w": agent(), "h": human(json!({})) });
    let site = json!({ "call": "h", "outcome": { "continue": ["do_step"] } });
    let pipelines = json!({
        "p": pipeline(json!([site.clone()])),
        "q": pipeline(guarded(json!([site]))),
    });
    let errors = phase_5_errors(actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[("misplaced_do_step", "pipeline p", "p/h")])
    );
}

#[test]
fn a_site_entry_overriding_the_action_do_step_passes() {
    let actions = json!({ "h": human(json!({ "continue": ["do_step"] })) });
    let pipelines = json!({
        "p": pipeline(json!([{ "call": "h", "outcome": { "continue": ["skip"] } }])),
    });
    loads(actions, pipelines);
}

#[test]
fn a_human_call_in_a_sequence_called_from_an_exceeded_chain_is_not_reached() {
    let actions = json!({
        "w": agent(),
        "h": human(json!({ "continue": ["do_step"] })),
        "s": sequence(json!([{ "call": "h" }])),
    });
    let pipelines = json!({ "q": pipeline(guarded(json!(["s"]))) });
    let errors = phase_5_errors(actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[("misplaced_do_step", "action s", "q/w/s/h")])
    );
}

#[test]
fn a_position_naming_no_call_site_fails() {
    let mut own = agent();
    own["outcome"] = json!({ "done": [{ "reset": { "call": "x", "rounds": "y" } }] });
    let actions = json!({ "w": agent(), "own": own });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "w", "rounds": [
                { "from": "nope", "max": 1, "exceeded": [{ "restart": "also_nope" }] },
            ] },
            { "call": "w", "as": "r1", "outcome": { "done": [{ "restart": "gone" }] } },
            { "call": "w", "as": "r2", "outcome": { "done": [{ "skip_to": "gone" }] } },
            { "call": "w", "as": "r3", "outcome": { "done": [
                { "reset": { "call": "gone", "rounds": "r1" } },
                { "restart": "r1" },
            ] } },
            { "call": "w", "as": "r4", "outcome": { "done": [
                { "reset": { "call": "r1", "rounds": "gone" } },
                { "restart": "r1" },
            ] } },
            { "call": "own" },
        ])),
    });
    let errors = phase_5_errors(actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[
            ("unknown_position", "pipeline p", "p/w"),
            ("unknown_position", "pipeline p", "p/r1"),
            ("unknown_position", "pipeline p", "p/r2"),
            ("unknown_position", "pipeline p", "p/r3"),
            ("unknown_position", "pipeline p", "p/r4"),
            ("misplaced_reset", "action own", "own"),
        ])
    );
}

#[test]
fn a_restart_forwards_or_a_skip_to_backwards_fails() {
    let actions = json!({ "w": agent() });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "w", "as": "a", "outcome": { "done": [{ "restart": "b" }] } },
            { "call": "w", "as": "b", "outcome": { "done": [{ "skip_to": "a" }] } },
            { "call": "w", "as": "c", "outcome": { "done": [{ "skip_to": "c" }] } },
            { "call": "w", "as": "d", "outcome": { "done": [{ "restart": "d" }] } },
            { "call": "w", "as": "e", "outcome": { "done": [{ "skip_to": "f" }] } },
            { "call": "w", "as": "f", "outcome": { "done": [{ "restart": "a" }] } },
        ])),
    });
    let errors = phase_5_errors(actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[
            ("wrong_direction", "pipeline p", "p/a"),
            ("wrong_direction", "pipeline p", "p/b"),
            ("wrong_direction", "pipeline p", "p/c"),
        ])
    );
}

#[test]
fn a_positional_control_in_an_action_own_chain_fails() {
    let mut exits = agent();
    exits["outcome"] = json!({ "done": [{ "exit": "x" }] });
    let mut skips = agent();
    skips["after"] = json!([{ "skip_to": "y" }]);
    let mut restarts = agent();
    restarts["on_status"] = json!({ "failed": [{ "restart": "z" }] });
    let actions = json!({ "exits": exits, "skips": skips, "restarts": restarts });
    let pipelines = json!({
        "p": pipeline(json!([{ "call": "exits" }, { "call": "skips" }, { "call": "restarts" }])),
    });
    let errors = phase_5_errors(actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[
            ("positional_in_action", "action exits", "exits"),
            ("positional_in_action", "action skips", "skips"),
            ("positional_in_action", "action restarts", "restarts"),
        ])
    );
}

#[test]
fn a_reset_without_a_backward_transfer_fails() {
    let reset = json!({ "reset": { "call": "w", "rounds": "s1" } });
    let ending = |last: Value| json!({ "done": [reset.clone(), last] });
    let actions = json!({ "w": agent() });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "w" },
            { "call": "w", "as": "s1", "outcome": ending(json!("skip")) },
            { "call": "w", "as": "s2", "outcome": ending(json!({ "skip_to": "s5" })) },
            { "call": "w", "as": "s3", "outcome": ending(json!({ "exit": "x" })) },
            { "call": "w", "as": "s4", "outcome": ending(json!("stop")) },
            { "call": "w", "as": "s5", "outcome": ending(json!("w")) },
        ])),
    });
    let errors = phase_5_errors(actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[
            ("misplaced_reset", "pipeline p", "p/s1"),
            ("misplaced_reset", "pipeline p", "p/s2"),
            ("misplaced_reset", "pipeline p", "p/s3"),
            ("misplaced_reset", "pipeline p", "p/s4"),
            ("misplaced_reset", "pipeline p", "p/s5"),
        ])
    );
}

#[test]
fn a_reset_before_a_restart_backwards_passes() {
    let actions = json!({ "w": agent() });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "w" },
            { "call": "w", "as": "s1", "outcome": { "done": [
                { "reset": { "call": "w", "rounds": "s1" } },
                { "restart": "w" },
            ] } },
        ])),
    });
    loads(actions, pipelines);
}

#[test]
fn a_control_expression_before_the_last_entry_fails() {
    let actions = json!({ "w": agent() });
    let pipelines = json!({
        "p": pipeline(json!([{ "call": "w", "outcome": { "done": ["skip", "stop"] } }])),
    });
    let errors = phase_5_errors(actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[("control_not_last", "pipeline p", "p/w")])
    );
}

#[test]
fn a_control_expression_in_a_limit_chain_fails() {
    let mut own = agent();
    own["outcome"] = json!({ "done": ["stop"] });
    let actions = json!({ "w": agent(), "own": own });
    let calls = json!([{ "call": "w" }]);
    let pipelines = json!({
        "p1": limited(calls.clone(), json!(["escalate", "stop"])),
        "p2": limited(calls.clone(), json!([{ "call": "w", "outcome": { "done": ["stop"] } }])),
        "p3": limited(calls.clone(), json!(["own"])),
        "p4": limited(calls, json!(["stop", "w"])),
    });
    let errors = phase_5_errors(actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[
            ("limit_control", "pipeline p1", "p1"),
            ("limit_control", "pipeline p2", "p2/w"),
            ("limit_control", "action own", "p3/own"),
            ("limit_control", "pipeline p4", "p4"),
        ])
    );
}

#[test]
fn a_sequence_called_from_a_limit_chain_refuses_only_stop_and_rematch() {
    let actions = json!({
        "w": agent(),
        "s": sequence(json!([
            { "call": "w", "as": "a", "outcome": { "done": ["stop"] } },
            { "call": "w", "as": "b", "outcome": { "done": ["rematch"] } },
            { "call": "w", "as": "c", "outcome": { "done": [{ "skip_to": "e" }] } },
            { "call": "w", "as": "d", "outcome": { "done": [{ "restart": "a" }] } },
            { "call": "w", "as": "e", "outcome": { "done": [{ "exit": "x" }] } },
        ])),
    });
    let pipelines = json!({
        "p": limited(
            json!([{ "call": "w" }]),
            json!([{ "call": "s", "outcome": { "x": [] } }]),
        ),
    });
    let errors = phase_5_errors(actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[
            ("limit_control", "action s", "p/s/a"),
            ("limit_control", "action s", "p/s/b"),
        ])
    );
}

#[test]
fn a_limit_chain_of_calls_passes() {
    let actions = json!({ "w": agent() });
    let pipelines = json!({
        "p": limited(json!([{ "call": "w" }]), json!(["escalate", "w"])),
    });
    loads(actions, pipelines);
}

/// The one entry at `at`.
fn only<'a>(ir: &'a Ir, at: &str) -> &'a RoutedCall {
    let entries = &ir.routing.calls[&path(at)];
    assert_eq!(entries.len(), 1, "{at}: {entries:#?}");
    &entries[0]
}

fn outcomes(call: &RoutedCall) -> Vec<String> {
    call.routing
        .outcomes
        .keys()
        .map(ToString::to_string)
        .collect()
}

#[test]
fn the_routing_table_holds_each_kind_of_call() {
    let mut loops = sequence(json!([{ "call": "w", "as": "again" }]));
    loops["before"] = json!([{ "call": "loops" }]);
    let mut holder = agent();
    holder["after"] = json!([{ "call": "s", "outcome": { "x": [] } }]);
    let actions = json!({
        "w": agent(),
        "s": sequence(json!([{ "call": "w", "outcome": { "done": [{ "exit": "x" }] } }])),
        "holder": holder,
        "loops": loops,
    });
    let pipelines = json!({
        "p": limited(
            json!([
                { "call": "w", "after": [{ "call": "merge_work_branch" }] },
                { "call": "holder" },
                { "call": "loops" },
            ]),
            json!(["w", "escalate"]),
        ),
    });
    let ir = loads(actions, pipelines);
    for (at, row) in &ir.table.rows {
        assert!(
            ir.routing.entries(at, &row.site).next().is_some(),
            "the row {at}"
        );
    }
    let statuses = [StatusKey::Failed, StatusKey::CannotProceed];
    for entries in ir.routing.calls.values() {
        for call in entries {
            assert!(
                statuses
                    .iter()
                    .all(|s| call.routing.statuses.contains_key(s))
            );
        }
    }
    assert_eq!(
        outcomes(only(&ir, "p/w/merge_work_branch")),
        ["clean", "conflicts"]
    );
    assert_eq!(outcomes(only(&ir, "p/holder/s")), ["done", "x"]);
    assert_eq!(outcomes(only(&ir, "p/holder/s/w")), ["done"]);
    assert_eq!(outcomes(only(&ir, "p/loops/loops")), ["done"]);
    assert_eq!(outcomes(only(&ir, "p/loops/again")), ["done"]);
    assert_eq!(outcomes(only(&ir, "p/escalate")), ["done"]);
    let held = only(&ir, "p/holder/s");
    let acknowledged = &held.routing.outcomes[&outcome("x")];
    assert_eq!(acknowledged.source, RouteSource::Site);
    assert!(acknowledged.chain.0.is_empty());
    assert_eq!(
        held.routing.outcomes[&outcome("done")].source,
        RouteSource::Unrouted
    );

    // A row and a limit chain call of one site share the path, under two limit levels.
    let entries = &ir.routing.calls[&path("p/w")];
    assert_eq!(entries.len(), 2, "{entries:#?}");
    let levels: BTreeSet<LimitLevel> = entries.iter().map(|call| call.limit).collect();
    assert_eq!(
        levels,
        BTreeSet::from([LimitLevel::Outside, LimitLevel::Chain])
    );
    for limit in [LimitLevel::Outside, LimitLevel::Chain] {
        let found = entries.iter().find(|call| call.limit == limit).unwrap();
        let got = ir
            .routing
            .get(&path("p/w"), &found.site, Reach::Ordinary, limit)
            .unwrap();
        assert_eq!(got.limit, limit);
    }
}

#[test]
fn the_switch_resolves_in_order() {
    let mut a = agent();
    a["outcomes"] = json!(["x", "y", "z"]);
    a["outcome"] = json!({ "y": ["skip"], "default": ["stop"] });
    a["on_status"] = json!({ "cannot_proceed": ["stop"] });
    let mut b = agent();
    b["outcomes"] = json!(["z"]);
    let actions = json!({ "a": a, "b": b });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "a", "outcome": { "x": ["skip"] }, "on_status": { "failed": ["stop"] } },
            { "call": "a", "as": "a2", "outcome": { "default": [] } },
            { "call": "b" },
        ])),
    });
    let ir = loads(actions, pipelines);
    let source = |at: &str, o: &str| only(&ir, at).routing.outcomes[&outcome(o)].source;
    assert_eq!(source("p/a", "x"), RouteSource::Site);
    assert_eq!(source("p/a", "y"), RouteSource::Action);
    assert_eq!(source("p/a", "z"), RouteSource::ActionDefault);
    assert_eq!(source("p/a2", "x"), RouteSource::SiteDefault);
    assert_eq!(source("p/a2", "y"), RouteSource::Action);
    assert_eq!(source("p/b", "z"), RouteSource::Unrouted);
    let status = |at: &str, s: StatusKey| only(&ir, at).routing.statuses[&s].source;
    assert_eq!(status("p/a", StatusKey::Failed), RouteSource::Site);
    assert_eq!(status("p/a", StatusKey::CannotProceed), RouteSource::Action);
    assert_eq!(status("p/b", StatusKey::Failed), RouteSource::Unrouted);
    assert_eq!(
        only(&ir, "p/a").routing.outcomes[&outcome("x")]
            .chain
            .0
            .len(),
        1
    );
}
