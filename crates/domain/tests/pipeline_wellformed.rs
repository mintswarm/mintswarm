//! The pipeline loader's phase 8: every call site reachable from the pipeline's entries, an
//! action's own chains counted only where its call's routing picks them; a way out of every
//! human call; every required sequence output assigned on `done`, `required_when` read at the
//! call site; unambiguous issue triggers under §6.8's precedence; and `pr` triggers whose keys
//! stand together and whose `check` names a check a call outside the check-event pipelines
//! carries.
//!
//! These tests load through `Driver::through(Phase::WELL_FORMED)`, so that later phases never
//! judge them.

#![cfg(test)]

use mintswarm_domain::pipeline::load::{
    DocumentSet, Driver, Ir, LoadContext, LoadError, LoadErrorCode, LoadFailure, LoadInput, Phase,
    SourceFile,
};
use mintswarm_domain::pipeline::trigger::select_issue;
use mintswarm_domain::pipeline::{Name, TriggerOn};
use serde_json::{Value, json};

const FILE: &str = "pipelines/a.yaml";

/// The title template of every fixture `check` key, listed beside [`FILE`].
const TITLE: &str = "checks/title.md";

/// An agent action with `fields` beside its `impl`.
fn agent(fields: Value) -> Value {
    let mut action = json!({ "impl": { "kind": "agent", "agent": "g" } });
    for (key, value) in fields.as_object().unwrap() {
        action[key] = value.clone();
    }
    action
}

/// A sequence action running `calls`, with `fields` beside its `impl`.
fn sequence(calls: Value, fields: Value) -> Value {
    let mut action = json!({ "impl": { "kind": "sequence", "calls": calls } });
    for (key, value) in fields.as_object().unwrap() {
        action[key] = value.clone();
    }
    action
}

/// The actions every load holds beside a test's own: the agents `a`, `b` and `x`; `w`, which
/// writes a plan and may answer `unchanged`; `two`, which answers `ok` or `bad`; and the human
/// action `ask`, which answers `yes` or `no`.
fn base_actions() -> Value {
    json!({
        "a": agent(json!({})),
        "b": agent(json!({})),
        "x": agent(json!({})),
        "w": agent(json!({ "outputs": { "plan": "plan" }, "outcomes": ["written", "unchanged"] })),
        "two": agent(json!({ "outcomes": ["ok", "bad"] })),
        "ask": {
            "impl": { "kind": "human", "who": { "action": "approve_pr" }, "prompt": "Ask" },
            "outcomes": ["yes", "no"],
        },
    })
}

/// Loads `actions`, beside [`base_actions`], and `pipelines` through phase 8.
fn run(actions: Value, pipelines: Value) -> Result<Ir, LoadFailure> {
    run_with(Driver::through(Phase::WELL_FORMED), actions, pipelines)
}

/// Loads `actions`, beside [`base_actions`], and `pipelines` with `driver`.
fn run_with(driver: Driver, actions: Value, pipelines: Value) -> Result<Ir, LoadFailure> {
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
    driver.run(
        LoadInput {
            project: DocumentSet {
                documents: vec![(FILE.to_owned(), document)],
                listing: [
                    (FILE.to_owned(), "0".repeat(64)),
                    (TITLE.to_owned(), "0".repeat(64)),
                ]
                .into(),
                contents: Default::default(),
            },
            packs: Vec::new(),
        },
        &LoadContext::default().with_tracker_actions(["approve_pr"]),
    )
}

/// Loads `actions` and `pipelines`, which must succeed.
fn loads(actions: Value, pipelines: Value) -> Ir {
    run(actions, pipelines).unwrap_or_else(|failure| panic!("{failure}"))
}

/// The errors of a load of `actions` and `pipelines`, which must stop in phase 8 with errors of
/// `code` only, in [`FILE`].
fn fails(actions: Value, pipelines: Value, code: LoadErrorCode) -> Vec<LoadError> {
    let failure = run(actions, pipelines).expect_err("the load fails");
    assert_eq!(failure.phase, Phase::WELL_FORMED, "{failure}");
    for error in &failure.errors {
        assert_eq!(error.code, code, "{failure}");
        assert_eq!(error.file, SourceFile::project(FILE), "{error}");
    }
    failure.errors
}

/// The call paths of `errors`, in order.
fn paths(errors: &[LoadError]) -> Vec<String> {
    errors
        .iter()
        .map(|error| error.call_path.to_string())
        .collect()
}

/// A pipeline triggered by a Task, running `calls`.
fn pipeline(calls: Value) -> Value {
    json!({ "trigger": { "issue": { "type": "Task" } }, "calls": calls })
}

/// The one pipeline `p`, running `calls`.
fn only(calls: Value) -> Value {
    json!({ "p": pipeline(calls) })
}

#[test]
fn an_unreachable_call_site_fails_naming_its_path() {
    let stopped = only(json!([{ "call": "a", "outcome": { "done": ["stop"] } }, { "call": "b" }]));
    let errors = fails(json!({}), stopped, LoadErrorCode::UnreachableCall);
    assert_eq!(paths(&errors), ["p/b"]);
    assert_eq!(errors[0].entry.as_ref().unwrap().to_string(), "pipeline p");

    // A dead sequence instance reports only its own path, not the calls below it.
    let actions = json!({ "s": sequence(json!([{ "call": "a" }, { "call": "b" }]), json!({})) });
    let dead = only(json!([{ "call": "a", "outcome": { "done": ["stop"] } }, { "call": "s" }]));
    let errors = fails(actions.clone(), dead, LoadErrorCode::UnreachableCall);
    assert_eq!(paths(&errors), ["p/s"]);

    loads(actions, only(json!([{ "call": "a" }, { "call": "s" }])));
}

#[test]
fn an_exceeded_chain_no_restart_triggers_fails() {
    // A `rounds` entry that no `restart` triggers leaves its `exceeded` calls unreachable.
    let calls = json!([
        { "call": "a", "rounds": [{ "from": "b", "max": 1, "exceeded": ["x"] }] },
        { "call": "b" },
    ]);
    let errors = fails(json!({}), only(calls), LoadErrorCode::UnreachableCall);
    assert_eq!(paths(&errors), ["p/a/x"]);
}

#[test]
fn a_shadowed_own_chain_is_not_unreachable() {
    // The action's own `default` chain and `failed` handler each hold a call; the site overrides
    // both, so neither chain runs, and neither is refused.
    let actions = json!({
        "own": agent(json!({
            "outcome": { "default": ["x"] },
            "on_status": { "failed": ["x"] },
        })),
    });
    let calls = json!([{
        "call": "own",
        "outcome": { "default": [] },
        "on_status": { "failed": [] },
    }]);
    loads(actions.clone(), only(calls));

    // Overriding only `failed` leaves the `default` chain picked: its call is reached.
    let calls = json!([{ "call": "own", "on_status": { "failed": [] } }]);
    loads(actions, only(calls));
}

#[test]
fn a_site_overriding_some_own_chains_keeps_the_others() {
    // `two`'s own map stops on both outcomes, each after a call. The site overrides only `ok`,
    // which falls through to `b`: `bad`'s own chain is still picked, and so reached.
    let actions = json!({
        "own": agent(json!({
            "outcomes": ["ok", "bad"],
            "outcome": { "ok": ["a", "stop"], "bad": ["x", "stop"] },
        })),
    });
    let calls = json!([{ "call": "own", "outcome": { "ok": [] } }, { "call": "b" }]);
    loads(actions.clone(), only(calls));

    // With no override, both own chains stop, so `b` is unreachable, and only `b` is refused.
    let calls = json!([{ "call": "own" }, { "call": "b" }]);
    let errors = fails(actions.clone(), only(calls), LoadErrorCode::UnreachableCall);
    assert_eq!(paths(&errors), ["p/b"]);

    // Overriding `ok` with a stop of its own: `b` stays unreachable, and the shadowed `ok`
    // chain's call `a` is not refused.
    let calls = json!([{ "call": "own", "outcome": { "ok": ["stop"] } }, { "call": "b" }]);
    let errors = fails(actions, only(calls), LoadErrorCode::UnreachableCall);
    assert_eq!(paths(&errors), ["p/b"]);
}

/// A pipeline whose human call `ask` is guarded against its own restarts, its outcomes routed
/// by `outcome`, with `before` and `after` around it.
fn asking(before: Value, outcome: Value, after: Value) -> Value {
    let mut calls = before.as_array().unwrap().clone();
    calls.push(json!({
        "call": "ask",
        "outcome": outcome,
        "rounds": [{ "from": "ask", "max": 1, "exceeded": ["skip"] }],
    }));
    calls.extend(after.as_array().unwrap().iter().cloned());
    only(Value::Array(calls))
}

#[test]
fn a_human_call_needs_a_way_out() {
    let itself = json!({ "restart": "ask" });
    let looping = asking(
        json!([{ "call": "a" }]),
        json!({ "yes": [itself], "no": [itself] }),
        json!([]),
    );
    let errors = fails(json!({}), looping, LoadErrorCode::NoWayOut);
    assert_eq!(paths(&errors), ["p/ask"]);

    let ways_out = [
        ("unrouted", json!({ "yes": [itself] }), json!([])),
        (
            "skip",
            json!({ "yes": [itself], "no": ["skip"] }),
            json!([]),
        ),
        (
            "skip_to",
            json!({ "yes": [itself], "no": [{ "skip_to": "b" }] }),
            json!([{ "call": "a", "as": "between" }, { "call": "b" }]),
        ),
        (
            "stop",
            json!({ "yes": [itself], "no": ["stop"] }),
            json!([]),
        ),
        ("a call", json!({ "yes": [itself], "no": ["x"] }), json!([])),
    ];
    for (way, outcome, after) in ways_out {
        run(json!({}), asking(json!([{ "call": "a" }]), outcome, after))
            .unwrap_or_else(|failure| panic!("{way}: {failure}"));
    }

    // In a sequence, `exit` leaves the call list.
    let actions = json!({
        "s": sequence(
            json!([{
                "call": "ask",
                "outcome": { "yes": [itself], "no": [{ "exit": "asked" }] },
                "rounds": [{ "from": "ask", "max": 1, "exceeded": ["skip"] }],
            }]),
            json!({}),
        ),
    });
    loads(
        actions,
        only(json!([{ "call": "s", "outcome": { "asked": [] } }])),
    );

    // A restart to an earlier call site is a way out.
    let earlier = only(json!([
        { "call": "a", "rounds": [{ "from": "ask", "max": 1, "exceeded": ["skip"] }] },
        {
            "call": "ask",
            "outcome": { "yes": [itself], "no": [{ "restart": "a" }] },
            "rounds": [{ "from": "ask", "max": 1, "exceeded": ["skip"] }],
        },
    ]));
    loads(json!({}), earlier);
}

/// A sequence `s` whose `plan` output, declared by `output`, is taken from `w`, which `skip`s
/// on `unchanged`, so its `plan` is absent on that path to `done`; it takes an optional `seed`.
fn skipping(output: Value) -> Value {
    json!({
        "s": sequence(
            json!([{ "call": "w", "outcome": { "unchanged": ["skip"] } }]),
            json!({
                "inputs": { "seed": { "kind": "plan", "optional": true } },
                "outputs": { "plan": output },
            }),
        ),
    })
}

#[test]
fn an_unassigned_sequence_output_fails() {
    let output = json!({ "kind": "plan", "from": "w:plan" });
    let errors = fails(
        skipping(output.clone()),
        only(json!([{ "call": "s" }, { "call": "s", "as": "again" }])),
        LoadErrorCode::UnassignedSequenceOutput,
    );
    assert_eq!(
        errors.len(),
        1,
        "folded per sequence and output: {errors:#?}"
    );
    let error = &errors[0];
    assert_eq!(error.entry.as_ref().unwrap().to_string(), "action s");
    assert_eq!(error.call_path.to_string(), "p/again");
    let related: Vec<String> = error.related.iter().map(|(_, p)| p.to_string()).collect();
    assert_eq!(related, ["p/s"]);
    assert!(error.message.contains("`plan`"), "{error}");

    // Assigned on every path to `done`, the output passes.
    let actions = json!({
        "s": sequence(json!([{ "call": "w" }]), json!({ "outputs": { "plan": output } })),
    });
    loads(actions, only(json!([{ "call": "s" }])));
}

#[test]
fn an_unassigned_sequence_output_names_each_instance_in_its_own_file() {
    // `s` and `outer`, which calls it, are defined in `a.yaml`; the pipeline that calls both is
    // in `b.yaml`. Each related place is the file that holds that instance's call.
    let output = json!({ "kind": "plan", "from": "w:plan" });
    let mut actions = base_actions();
    for (name, action) in skipping(output).as_object().unwrap() {
        actions[name] = action.clone();
    }
    actions["outer"] = sequence(json!([{ "call": "s" }]), json!({}));
    let definitions = json!({
        "version": 1,
        "agents": { "g": {} },
        "artefacts": { "plan": {} },
        "actions": actions,
    });
    let calls = json!([{ "call": "s" }, { "call": "s", "as": "again" }, { "call": "outer" }]);
    let pipelines = json!({ "version": 1, "pipelines": only(calls) });
    let other = "pipelines/b.yaml";
    let failure = Driver::through(Phase::WELL_FORMED)
        .run(
            LoadInput {
                project: DocumentSet {
                    documents: vec![
                        (FILE.to_owned(), definitions),
                        (other.to_owned(), pipelines),
                    ],
                    listing: [FILE, other]
                        .map(|path| (path.to_owned(), "0".repeat(64)))
                        .into(),
                    contents: Default::default(),
                },
                packs: Vec::new(),
            },
            &LoadContext::default().with_tracker_actions(["approve_pr"]),
        )
        .expect_err("the load fails");
    assert_eq!(failure.phase, Phase::WELL_FORMED, "{failure}");
    assert_eq!(failure.errors.len(), 1, "{failure}");
    let error = &failure.errors[0];
    assert_eq!(error.code, LoadErrorCode::UnassignedSequenceOutput);
    assert_eq!(
        error.file,
        SourceFile::project(FILE),
        "the sequence's definition"
    );
    assert_eq!(error.entry.as_ref().unwrap().to_string(), "action s");
    assert_eq!(error.call_path.to_string(), "p/again");
    let related: Vec<(SourceFile, String)> = error
        .related
        .iter()
        .map(|(file, path)| (file.clone(), path.to_string()))
        .collect();
    assert_eq!(
        related,
        [
            (SourceFile::project(FILE), "p/outer/s".to_owned()),
            (SourceFile::project(other), "p/s".to_owned()),
        ]
    );
}

#[test]
fn a_required_output_without_from_fails() {
    let actions = json!({
        "s": sequence(json!([{ "call": "w" }]), json!({ "outputs": { "plan": "plan" } })),
    });
    let errors = fails(
        actions,
        only(json!([{ "call": "s" }])),
        LoadErrorCode::UnassignedSequenceOutput,
    );
    assert_eq!(paths(&errors), ["p/s"]);
}

#[test]
fn an_optional_output_passes() {
    let output = json!({ "kind": "plan", "from": "w:plan", "optional": true });
    loads(skipping(output), only(json!([{ "call": "s" }])));
}

#[test]
fn a_required_when_output_follows_its_input_at_the_call_site() {
    let output = json!({ "kind": "plan", "from": "w:plan", "required_when": "seed" });

    // Unbound at the call site: the output is optional there.
    loads(skipping(output.clone()), only(json!([{ "call": "s" }])));

    // Bound at the call site: it is required, and a path to `done` leaves it unassigned.
    let bound = only(json!([
        { "call": "w", "as": "first" },
        { "call": "s", "with": { "seed": "first:plan" } },
    ]));
    let errors = fails(
        skipping(output.clone()),
        bound,
        LoadErrorCode::UnassignedSequenceOutput,
    );
    assert_eq!(paths(&errors), ["p/s"]);

    // One instance binds it and one does not: only the binding instance is refused.
    let mixed = only(json!([
        { "call": "w", "as": "first" },
        { "call": "s", "as": "loose" },
        { "call": "s", "with": { "seed": "first:plan" } },
    ]));
    let errors = fails(
        skipping(output),
        mixed,
        LoadErrorCode::UnassignedSequenceOutput,
    );
    assert_eq!(paths(&errors), ["p/s"]);
    assert!(errors[0].related.is_empty(), "{:#?}", errors[0]);
}

/// A pipeline triggered by an issue of type Task with `labels` and, when given, `trust`.
fn triggered(labels: &[&str], trust: Option<&str>) -> Value {
    let mut issue = json!({ "type": "Task", "labels": labels });
    if let Some(trust) = trust {
        issue["trust"] = json!(trust);
    }
    json!({ "trigger": { "issue": issue }, "calls": [{ "call": "a" }] })
}

/// `errors`' one error names the pipelines `first`, as its entry and call path, and `second`,
/// related.
fn names_both(errors: &[LoadError], first: &str, second: &str) {
    assert_eq!(errors.len(), 1, "{errors:#?}");
    let error = &errors[0];
    assert_eq!(
        error.entry.as_ref().unwrap().to_string(),
        format!("pipeline {first}")
    );
    assert_eq!(error.call_path.to_string(), first);
    let related: Vec<String> = error.related.iter().map(|(_, p)| p.to_string()).collect();
    assert_eq!(related, [second]);
}

#[test]
fn issue_trigger_precedence() {
    let clash = json!({ "p": triggered(&["a", "b"], None), "q": triggered(&["a", "c"], None) });
    let errors = fails(json!({}), clash, LoadErrorCode::AmbiguousTrigger);
    names_both(&errors, "p", "q");

    let nested = json!({ "p": triggered(&["a"], None), "q": triggered(&["a", "b"], None) });
    let ir = loads(json!({}), nested);
    let triggers = ir.namespace.pipelines.iter().filter_map(|(name, defined)| {
        match &defined.value.trigger.on {
            TriggerOn::Issue(trigger) => Some((name, trigger)),
            _ => None,
        }
    });
    let chosen = select_issue(triggers, "Task", &["a", "b"], false);
    assert_eq!(chosen, Some(&Name::parse("q").unwrap()));

    // Another type, or a trigger of another form, never clashes.
    let mut other = triggered(&["a", "c"], None);
    other["trigger"]["issue"]["type"] = json!("Bug");
    loads(
        json!({}),
        json!({ "p": triggered(&["a", "b"], None), "q": other }),
    );
}

#[test]
fn equal_issue_triggers_fail() {
    let equal = json!({ "p": triggered(&["a"], None), "q": triggered(&["a"], None) });
    let errors = fails(json!({}), equal, LoadErrorCode::DuplicateTrigger);
    names_both(&errors, "p", "q");

    let trusted = json!({ "p": triggered(&["a"], None), "q": triggered(&["a"], Some("trusted")) });
    let errors = fails(json!({}), trusted, LoadErrorCode::AmbiguousTrigger);
    names_both(&errors, "p", "q");

    // The containing label set wins whatever the trust.
    let nested =
        json!({ "p": triggered(&["a"], None), "q": triggered(&["a", "b"], Some("trusted")) });
    loads(json!({}), nested);
}

/// A call site's `check` key naming `name`.
fn check(name: &str) -> Value {
    json!({ "name": name, "title": TITLE, "conclusions": { "default": "success" } })
}

/// A Task pipeline whose one call carries the check `mintswarm/gates`.
fn carrier() -> Value {
    pipeline(json!([{ "call": "a", "check": check("mintswarm/gates") }]))
}

/// A pipeline on the `pr` trigger `pr`, running `b`.
fn on_pr(pr: Value) -> Value {
    json!({ "trigger": { "pr": pr }, "calls": [{ "call": "b" }] })
}

/// The `pr` trigger on both check events of `mintswarm/gates`, its `action` and `sender` given.
fn check_events() -> Value {
    json!({
        "events": ["requested_action", "rerequested"],
        "check": "mintswarm/gates",
        "action": "rerun",
        "sender": [{ "action": "approve_pr" }],
    })
}

/// `check_events()` with `changes` written over it, a null removing its key.
fn changed(changes: Value) -> Value {
    let mut pr = check_events();
    for (key, value) in changes.as_object().unwrap() {
        if value.is_null() {
            pr.as_object_mut().unwrap().remove(key);
        } else {
            pr[key] = value.clone();
        }
    }
    pr
}

/// The `pr` trigger `pr` beside [`carrier`] fails with one `trigger_keys` at the pipeline `r`.
fn keys_fail(pr: Value) {
    let errors = fails(
        json!({}),
        json!({ "c": carrier(), "r": on_pr(pr.clone()) }),
        LoadErrorCode::TriggerKeys,
    );
    assert_eq!(paths(&errors), ["r"], "{pr}");
    assert_eq!(
        errors[0].entry.as_ref().unwrap().to_string(),
        "pipeline r",
        "{pr}"
    );
}

#[test]
fn a_check_event_trigger_loads() {
    let pipelines = json!({ "c": carrier(), "r": on_pr(check_events()) });
    loads(json!({}), pipelines.clone());

    // Through every phase, each pipeline with a state.
    let mut stated = pipelines;
    for name in ["c", "r"] {
        stated[name]["state"] = json!("implementing");
    }
    run_with(Driver::standard(), json!({}), stated).unwrap_or_else(|failure| panic!("{failure}"));
}

#[test]
fn mixed_event_classes_fail() {
    keys_fail(changed(
        json!({ "events": ["requested_action", "checks_failed"] }),
    ));
    keys_fail(changed(
        json!({ "events": ["rerequested", "synchronize"], "action": null }),
    ));
    keys_fail(json!({ "events": ["checks_failed", "opened"] }));
}

#[test]
fn check_follows_check_events() {
    keys_fail(changed(
        json!({ "events": ["rerequested"], "check": null, "action": null }),
    ));
    keys_fail(json!({ "events": ["synchronize"], "check": "mintswarm/gates" }));
}

#[test]
fn action_follows_requested_action() {
    keys_fail(changed(
        json!({ "events": ["requested_action"], "action": null }),
    ));
    for action in ["continue", "accept"] {
        keys_fail(changed(json!({ "action": action })));
    }
    keys_fail(changed(json!({ "events": ["rerequested"] })));
    let rerequested = changed(json!({ "events": ["rerequested"], "action": null }));
    loads(
        json!({}),
        json!({ "c": carrier(), "r": on_pr(rerequested) }),
    );
}

#[test]
fn check_events_need_a_human_sender() {
    keys_fail(changed(json!({ "sender": null })));
    keys_fail(changed(
        json!({ "sender": ["keeper", { "action": "approve_pr" }] }),
    ));
}

#[test]
fn unknown_check_reads_calls_outside_check_event_pipelines() {
    let unknown = |actions: Value, pipelines: Value| {
        let errors = fails(actions, pipelines, LoadErrorCode::UnknownCheck);
        assert_eq!(paths(&errors), ["r"]);
    };
    let carrying = |calls: Value| sequence(calls, json!({}));

    // No call site carries the name.
    let other = pipeline(json!([{ "call": "a", "check": check("mintswarm/other") }]));
    unknown(json!({}), json!({ "c": other, "r": on_pr(check_events()) }));

    // Only a sequence that nothing calls carries it.
    let uncalled =
        json!({ "s": carrying(json!([{ "call": "a", "check": check("mintswarm/gates") }])) });
    unknown(
        uncalled,
        json!({ "c": pipeline(json!([{ "call": "a" }])), "r": on_pr(check_events()) }),
    );

    // Only the check-event pipeline's own call site carries it.
    let own = json!({
        "trigger": { "pr": check_events() },
        "calls": [{ "call": "b", "check": check("mintswarm/gates") }],
    });
    unknown(
        json!({}),
        json!({ "c": pipeline(json!([{ "call": "a" }])), "r": own }),
    );

    // A call-list site of a called sequence, a call in an `outcome` chain and an `after` hook
    // each carry it.
    let called =
        json!({ "s": carrying(json!([{ "call": "a", "check": check("mintswarm/gates") }])) });
    loads(
        called,
        json!({ "c": pipeline(json!([{ "call": "s" }])), "r": on_pr(check_events()) }),
    );
    let chained = pipeline(json!([{
        "call": "two",
        "outcome": { "ok": [{ "call": "a", "check": check("mintswarm/gates") }] },
    }]));
    loads(
        json!({}),
        json!({ "c": chained, "r": on_pr(check_events()) }),
    );
    let hooked = pipeline(json!([{
        "call": "a",
        "after": [{ "call": "b", "check": check("mintswarm/gates") }],
    }]));
    loads(
        json!({}),
        json!({ "c": hooked, "r": on_pr(check_events()) }),
    );
}
