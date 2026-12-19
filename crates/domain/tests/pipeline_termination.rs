//! The pipeline loader's phase 6: a guard on every backward transfer, counter rank and the
//! reset rule, the shape of `exceeded` chains, the acyclic invocation graph, and the counters and
//! ranks recorded in the loop table.
//!
//! These tests load through `Driver::through(Phase::TERMINATION)`, so that later phases never
//! judge them. `a_call_is_cut_only_in_definitions_with_an_invocation_cycle` also loads each of
//! its definitions through `Phase::EXPAND`, to find the calls phase 3 cut.

#![cfg(test)]

use std::collections::BTreeSet;

use mintswarm_domain::pipeline::load::{
    DocumentSet, Driver, EntryCategory, EntryRef, ExpandedCall, Ir, LoadContext, LoadError,
    LoadFailure, LoadInput, Phase, SourceFile, Target,
};
use mintswarm_domain::pipeline::{CallPath, Name};
use serde_json::{Value, json};

const FILE: &str = "pipelines/a.yaml";

/// A one-document project, [`FILE`], with the agent `g`, `actions` and `pipelines`.
fn definitions(actions: Value, pipelines: Value) -> DocumentSet {
    let document = json!({
        "version": 1,
        "agents": { "g": {} },
        "actions": actions,
        "pipelines": pipelines,
    });
    DocumentSet {
        documents: vec![(FILE.to_owned(), document)],
        listing: [(FILE.to_owned(), "0".repeat(64))].into(),
        contents: Default::default(),
    }
}

/// Loads `actions` and `pipelines` through phase 6.
fn run(actions: Value, pipelines: Value) -> Result<Ir, LoadFailure> {
    Driver::through(Phase::TERMINATION).run(
        LoadInput {
            project: definitions(actions, pipelines),
            packs: Vec::new(),
        },
        &LoadContext::default().with_tracker_actions(["approve_pr"]),
    )
}

/// Loads `actions` and `pipelines`, which must succeed.
fn loads(actions: Value, pipelines: Value) -> Ir {
    run(actions, pipelines).unwrap_or_else(|failure| panic!("{failure}"))
}

/// The errors of a load of `actions` and `pipelines`, which must stop in phase 6, each in
/// [`FILE`].
fn phase_6_errors(actions: Value, pipelines: Value) -> Vec<LoadError> {
    let failure = run(actions, pipelines).expect_err("the load fails");
    assert_eq!(failure.phase, Phase::TERMINATION, "{failure}");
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

/// The paths of `error`'s related places, each in [`FILE`].
fn related(error: &LoadError) -> Vec<String> {
    error
        .related
        .iter()
        .map(|(file, path)| {
            assert_eq!(*file, SourceFile::project(FILE), "{error}");
            path.to_string()
        })
        .collect()
}

fn name(text: &str) -> Name {
    Name::parse(text).unwrap()
}

/// A pipeline triggered by a Task, running `calls`.
fn pipeline(calls: Value) -> Value {
    json!({ "trigger": { "issue": { "type": "Task" } }, "calls": calls })
}

fn sequence(calls: Value) -> Value {
    json!({ "impl": { "kind": "sequence", "calls": calls } })
}

/// An agent action running `g`.
fn agent() -> Value {
    json!({ "impl": { "kind": "agent", "agent": "g" } })
}

/// An agent action producing a `verdict`, as `check_verdict`'s `assessment` needs.
fn assessor() -> Value {
    json!({ "impl": { "kind": "agent", "agent": "g" }, "outputs": { "verdict": "verdict" } })
}

/// A human action returning `continue` and `accept`.
fn human() -> Value {
    json!({
        "impl": { "kind": "human", "who": { "action": "approve_pr" }, "prompt": "Look" },
        "outcomes": ["continue", "accept"],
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
fn an_unguarded_restart_fails_naming_file_entry_and_call_path() {
    let actions = json!({
        "w": agent(),
        "s": sequence(json!([
            { "call": "w", "as": "a" },
            { "call": "w", "as": "o", "outcome": { "done": [{ "restart": "a" }] } },
        ])),
    });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "w", "as": "a" },
            { "call": "w", "as": "o", "outcome": { "done": [{ "restart": "a" }] } },
            { "call": "w", "as": "st", "on_status": { "failed": [{ "restart": "a" }] } },
            { "call": "w", "as": "k", "after": [{ "restart": "a" }] },
            { "call": "w", "as": "n", "outcome": { "done": [
                { "call": "w", "as": "inner", "outcome": { "done": [{ "restart": "a" }] } },
            ] } },
            { "call": "s" },
        ])),
    });
    let errors = phase_6_errors(actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[
            ("unguarded_transfer", "pipeline p", "p/o"),
            ("unguarded_transfer", "pipeline p", "p/st"),
            ("unguarded_transfer", "pipeline p", "p/k"),
            ("unguarded_transfer", "pipeline p", "p/n/inner"),
            ("unguarded_transfer", "action s", "s/o"),
        ])
    );
    for error in &errors {
        assert!(error.message.contains("`restart: a`"), "{error}");
    }
}

#[test]
fn an_unguarded_restart_in_a_timeout_chain_fails() {
    let actions = json!({ "w": agent(), "approve": human() });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "w" },
            { "call": "approve", "timeouts": [{ "after": "1d", "then": [{ "restart": "w" }] }] },
        ])),
    });
    let errors = phase_6_errors(actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[("unguarded_transfer", "pipeline p", "p/approve")])
    );
}

#[test]
fn a_guarded_restart_passes() {
    let actions = json!({ "w": agent() });
    loads(actions, json!({ "p": pipeline(guarded(json!(["skip"]))) }));
}

#[test]
fn an_unguarded_restart_behind_a_reset_gives_one_error() {
    let actions = json!({ "w": agent() });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "w", "as": "a", "rounds": [{ "from": "r", "max": 1, "exceeded": ["skip"] }] },
            { "call": "w", "as": "b" },
            { "call": "w", "as": "r", "outcome": { "done": [
                { "reset": { "call": "a", "rounds": "r" } },
                { "restart": "b" },
            ] } },
        ])),
    });
    let errors = phase_6_errors(actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[("unguarded_transfer", "pipeline p", "p/r")])
    );
}

#[test]
fn a_reset_of_an_equal_or_higher_ranked_counter_fails() {
    let actions = json!({ "w": agent() });
    // `(a, r)` is the counter the restart consumes.
    let equal = json!([
        { "call": "w", "as": "a", "rounds": [{ "from": "r", "max": 1, "exceeded": ["skip"] }] },
        { "call": "w", "as": "r", "outcome": { "done": [
            { "reset": { "call": "a", "rounds": "r" } },
            { "restart": "a" },
        ] } },
    ]);
    // `(a, r2)` outranks `(a, r1)`, since `r2` comes later.
    let same_call = json!([
        { "call": "w", "as": "a", "rounds": [
            { "from": "r1", "max": 1, "exceeded": ["skip"] },
            { "from": "r2", "max": 1, "exceeded": ["skip"] },
        ] },
        { "call": "w", "as": "r1", "outcome": { "done": [
            { "reset": { "call": "a", "rounds": "r2" } },
            { "restart": "a" },
        ] } },
        { "call": "w", "as": "r2", "outcome": { "done": [{ "restart": "a" }] } },
    ]);
    // `(a, c)` outranks `(b, c)`, since `a` comes earlier.
    let earlier_call = json!([
        { "call": "w", "as": "a", "rounds": [{ "from": "c", "max": 1, "exceeded": ["skip"] }] },
        { "call": "w", "as": "b", "rounds": [{ "from": "c", "max": 1, "exceeded": ["skip"] }] },
        { "call": "w", "as": "c", "outcome": { "done": [
            { "reset": { "call": "a", "rounds": "c" } },
            { "restart": "b" },
        ] } },
    ]);
    let pipelines = json!({
        "p": pipeline(equal),
        "q": pipeline(same_call),
        "u": pipeline(earlier_call),
    });
    let errors = phase_6_errors(actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[
            ("reset_rank", "pipeline p", "p/r"),
            ("reset_rank", "pipeline q", "q/r1"),
            ("reset_rank", "pipeline u", "u/c"),
        ])
    );
    let at_u = errors
        .iter()
        .find(|error| error.call_path.to_string() == "u/c")
        .unwrap();
    assert!(at_u.message.contains("`(a, c)`"), "{at_u}");
    assert!(at_u.message.contains("`(b, c)`"), "{at_u}");
}

#[test]
fn a_reset_of_a_missing_counter_fails() {
    let actions = json!({ "w": agent() });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "w", "as": "a", "rounds": [{ "from": "r", "max": 1, "exceeded": ["skip"] }] },
            { "call": "w", "as": "x" },
            { "call": "w", "as": "r", "outcome": { "done": [
                { "reset": { "call": "a", "rounds": "x" } },
                { "restart": "a" },
            ] } },
        ])),
    });
    let errors = phase_6_errors(actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[("unknown_counter", "pipeline p", "p/r")])
    );
}

#[test]
fn an_exceeded_chain_that_re_enters_its_loop_fails() {
    let actions = json!({ "w": agent(), "v": agent() });
    let pipelines = json!({
        "p": pipeline(guarded(json!([{ "restart": "w" }]))),
        "q": pipeline(guarded(json!([
            { "call": "v", "outcome": { "done": [{ "restart": "w" }] } },
        ]))),
    });
    let errors = phase_6_errors(actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[
            ("exceeded_reentry", "pipeline p", "p/w"),
            ("exceeded_reentry", "pipeline q", "q/w"),
        ])
    );
    assert_eq!(related(&errors[0]), ["p/w"]);
    assert_eq!(related(&errors[1]), ["q/w/v"]);
    assert!(errors[0].message.contains("`(w, r)`"), "{}", errors[0]);
}

#[test]
fn two_exceeded_chains_restarting_each_other_fail() {
    let actions = json!({ "w": agent() });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "w", "as": "a", "rounds": [
                { "from": "r", "max": 1, "exceeded": [{ "restart": "b" }] },
            ] },
            { "call": "w", "as": "b", "rounds": [
                { "from": "r", "max": 1, "exceeded": [{ "restart": "a" }] },
            ] },
            { "call": "w", "as": "r", "outcome": { "done": [{ "restart": "a" }] } },
        ])),
    });
    let errors = phase_6_errors(actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[("exceeded_reentry", "pipeline p", "p/a")])
    );
    assert_eq!(related(&errors[0]), ["p/a", "p/b"]);
    assert!(errors[0].message.contains("`(a, r)`"), "{}", errors[0]);
    assert!(errors[0].message.contains("`(b, r)`"), "{}", errors[0]);
}

#[test]
fn an_inner_exceeded_chain_restarting_an_outer_loop_passes() {
    let actions = json!({ "w": agent() });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "w", "as": "a", "rounds": [{ "from": "r", "max": 2, "exceeded": ["skip"] }] },
            { "call": "w", "as": "b", "rounds": [
                { "from": "r", "max": 1, "exceeded": [{ "restart": "a" }] },
            ] },
            { "call": "w", "as": "r", "outcome": { "done": [{ "restart": "b" }] } },
        ])),
    });
    let ir = loads(actions, pipelines);
    let loops = &ir.loops.lists[&EntryRef::new(EntryCategory::Pipeline, "p")];
    assert_eq!(loops.transfers.len(), 2, "{loops:#?}");
}

#[test]
fn an_unguarded_restart_from_an_exceeded_chain_fails() {
    let actions = json!({ "w": agent() });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "w", "as": "a", "rounds": [
                { "from": "r", "max": 1, "exceeded": [{ "restart": "b" }] },
            ] },
            { "call": "w", "as": "b" },
            { "call": "w", "as": "r", "outcome": { "done": [{ "restart": "a" }] } },
        ])),
    });
    let errors = phase_6_errors(actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[("unguarded_transfer", "pipeline p", "p/a")])
    );
}

#[test]
fn an_outcome_or_hook_cycle_between_actions_fails() {
    let mut x = agent();
    x["outcome"] = json!({ "done": ["y"] });
    let mut y = agent();
    y["outcome"] = json!({ "done": ["x"] });
    let outcome_cycle = json!({ "x": x, "y": y });
    let mut x = agent();
    x["after"] = json!(["y"]);
    let mut y = agent();
    y["before"] = json!(["x"]);
    let hook_cycle = json!({ "x": x, "y": y });
    for actions in [outcome_cycle, hook_cycle] {
        let pipelines = json!({ "p": pipeline(json!([{ "call": "x" }])) });
        let errors = phase_6_errors(actions, pipelines);
        assert_eq!(
            summary(&errors),
            expected(&[("invocation_cycle", "action x", "x/y/x")])
        );
        assert_eq!(related(&errors[0]), ["x/y", "x/y/x"]);
        assert!(errors[0].message.contains("x/y, x/y/x"), "{}", errors[0]);
    }
}

#[test]
fn an_action_parameter_cycle_fails() {
    // A literal `assessment`, whose hook calls the sequence holding the `check_verdict` call.
    let mut a = assessor();
    a["after"] = json!(["s"]);
    let literal = json!({
        "a": a,
        "s": sequence(json!([{ "call": "check_verdict", "params": { "assessment": "a" } }])),
    });
    let literal_pipelines = json!({ "p": pipeline(json!([{ "call": "s" }])) });

    // One hop: `h` gives `check_verdict` its `p`, and a caller of `h` gives `p` the literal.
    let mut h = sequence(json!([
        { "call": "check_verdict", "params": { "assessment": "$param.p" } },
    ]));
    h["params"] = json!({ "p": { "type": "string" } });
    let mut a = assessor();
    a["after"] = json!([{ "call": "h", "params": { "p": "a" } }]);
    let one_hop = json!({ "a": a, "h": h.clone() });
    let one_hop_pipelines = json!({
        "p": pipeline(json!([{ "call": "h", "params": { "p": "a" } }])),
    });

    // Two hops: `g` passes its `q` on to `h`'s `p`.
    let mut g = sequence(json!([{ "call": "h", "params": { "p": "$param.q" } }]));
    g["params"] = json!({ "q": { "type": "string" } });
    let mut a = assessor();
    a["after"] = json!([{ "call": "g", "params": { "q": "a" } }]);
    let two_hops = json!({ "a": a, "g": g, "h": h });
    let two_hops_pipelines = json!({
        "p": pipeline(json!([{ "call": "g", "params": { "q": "a" } }])),
    });

    let cases = [
        (literal, literal_pipelines, vec!["a/s", "a/s/check_verdict"]),
        (one_hop, one_hop_pipelines, vec!["a/h", "a/h/check_verdict"]),
        (
            two_hops,
            two_hops_pipelines,
            vec!["a/g", "a/g/h", "a/g/h/check_verdict"],
        ),
    ];
    for (actions, pipelines, paths) in cases {
        let errors = phase_6_errors(actions, pipelines);
        let last = paths.last().unwrap();
        assert_eq!(
            summary(&errors),
            expected(&[("invocation_cycle", "action a", last)])
        );
        assert_eq!(related(&errors[0]), paths);
        let message = &errors[0].message;
        assert!(message.contains("`assessment`"), "{}", errors[0]);
        for path in &paths {
            assert!(message.contains(path), "{}", errors[0]);
        }
    }
}

#[test]
fn the_loop_table_ranks_the_counters_of_a_call_list() {
    let actions = json!({
        "w": agent(),
        "s": sequence(json!([
            { "call": "w", "rounds": [
                { "from": "gates", "max": 3, "exceeded": [{ "exit": "x" }] },
                { "from": "review", "max": 5, "exceeded": ["skip"] },
            ] },
            { "call": "w", "as": "gates", "outcome": { "done": [{ "restart": "w" }] } },
            { "call": "w", "as": "review", "outcome": { "done": [
                { "reset": { "call": "w", "rounds": "gates" } },
                { "restart": "w" },
            ] } },
        ])),
    });
    let pipelines = json!({ "p": pipeline(json!([{ "call": "s", "outcome": { "x": [] } }])) });
    let ir = loads(actions, pipelines);
    let loops = &ir.loops.lists[&EntryRef::new(EntryCategory::Action, "s")];
    let ranked: Vec<(String, String, u32, usize)> = loops
        .counters
        .iter()
        .map(|c| (c.guarded.to_string(), c.from.to_string(), c.max, c.rank))
        .collect();
    assert_eq!(
        ranked,
        [
            ("w".to_owned(), "review".to_owned(), 5, 0),
            ("w".to_owned(), "gates".to_owned(), 3, 1),
        ]
    );
    let review = loops.counter(&name("w"), &name("review")).unwrap();
    let gates = loops.counter(&name("w"), &name("gates")).unwrap();
    let transfer = loops
        .transfers
        .iter()
        .find(|t| t.path == CallPath::parse("s/review").unwrap())
        .unwrap();
    assert_eq!(transfer.consumed, review);
    assert_eq!(transfer.resets, [gates]);
    assert!(
        ir.loops
            .lists
            .contains_key(&EntryRef::new(EntryCategory::Pipeline, "p"))
    );
}

/// The kinds of chain a call site holds.
const SITE_CHAINS: [&str; 6] = [
    "outcome",
    "on_status",
    "rounds",
    "timeouts",
    "before",
    "after",
];

/// A site calling `call` as `name`, holding `chain` in its chain of `kind`.
fn site_with(call: &str, name: &str, kind: &str, chain: Value) -> Value {
    let mut site = json!({ "call": call, "as": name });
    match kind {
        "outcome" => site["outcome"] = json!({ "done": chain }),
        "on_status" => site["on_status"] = json!({ "failed": chain }),
        "rounds" => site["rounds"] = json!([{ "from": "r", "max": 1, "exceeded": chain }]),
        "timeouts" => site["timeouts"] = json!([{ "after": "1d", "then": chain }]),
        "before" => site["before"] = chain,
        "after" => site["after"] = chain,
        _ => unreachable!("{kind}"),
    }
    site
}

/// The forms in which an action's own definition runs another action.
const OWN_FORMS: [&str; 9] = [
    "outcome",
    "on_status",
    "before",
    "after",
    "rewind",
    "builtin",
    "nested",
    "assessment",
    "sequence",
];

/// An action producing a `verdict` whose own definition runs `target` in `form`, or nothing
/// when `form` is `None`.
fn own(form: Option<&str>, target: &str) -> Value {
    let mut action = assessor();
    match form {
        None => {}
        Some("outcome") => action["outcome"] = json!({ "done": [target] }),
        Some("on_status") => action["on_status"] = json!({ "failed": [target] }),
        Some("before") => action["before"] = json!([target]),
        Some("after") => action["after"] = json!([target]),
        Some("rewind") => action["rewind"] = json!([target]),
        Some("builtin") => action["after"] = json!([{ "call": "commit", "after": [target] }]),
        Some("nested") => {
            action["after"] = json!([
                { "call": target, "as": "n", "after": [{ "call": target, "as": "m" }] },
            ]);
        }
        Some("assessment") => {
            action["after"] =
                json!([{ "call": "check_verdict", "params": { "assessment": target } }]);
        }
        Some("sequence") => {
            action = sequence(json!([{ "call": target }]));
            action["outputs"] = json!({ "verdict": "verdict" });
        }
        Some(form) => unreachable!("{form}"),
    }
    action
}

/// The pipelines that nest `x`, then `y`, then a built-in, then `x` again: one in each kind of
/// a call site's chain, and one in the trigger's `limit.exceeded` chain.
fn nesting_pipelines() -> Vec<Value> {
    let mut pipelines = Vec::new();
    for kind in SITE_CHAINS {
        let builtin = site_with("commit", "b", kind, json!([{ "call": "x", "as": "again" }]));
        let y = site_with("y", "y", kind, json!([builtin]));
        let mut calls = vec![site_with("x", "x", kind, json!([y]))];
        if kind == "rounds" {
            calls.push(
                json!({ "call": "x", "as": "r", "outcome": { "done": [{ "restart": "x" }] } }),
            );
        }
        pipelines.push(pipeline(Value::Array(calls)));
    }
    let builtin = json!({ "call": "commit", "after": [{ "call": "x", "as": "again" }] });
    let y = json!({ "call": "y", "after": [builtin] });
    let mut limited = pipeline(json!([{ "call": "x" }]));
    limited["trigger"]["limit"] = json!({
        "per": "pr", "group": "g", "max": 1,
        "exceeded": [{ "call": "x", "after": [y] }],
    });
    pipelines.push(limited);
    pipelines
}

/// Whether `call`, or a call held below it, is cut: a call of a namespace action without its
/// instance.
fn has_cut(call: &ExpandedCall) -> bool {
    (matches!(call.target, Target::Defined(_)) && call.action.is_none())
        || call.held.iter().any(has_cut)
}

#[test]
fn a_call_is_cut_only_in_definitions_with_an_invocation_cycle() {
    let mut owns = vec![(None, "x")];
    for form in OWN_FORMS {
        owns.extend([(Some(form), "x"), (Some(form), "y")]);
    }
    let (mut loaded, mut refused) = (0, 0);
    for pipelines in nesting_pipelines() {
        let pipelines = json!({ "p": pipelines });
        for (x_form, x_target) in &owns {
            for (y_form, y_target) in &owns {
                let actions = json!({ "x": own(*x_form, x_target), "y": own(*y_form, y_target) });
                let input = LoadInput {
                    project: definitions(actions.clone(), pipelines.clone()),
                    packs: Vec::new(),
                };
                let context = LoadContext::default().with_tracker_actions(["approve_pr"]);
                let ir = match Driver::through(Phase::EXPAND).run(input, &context) {
                    Ok(ir) => ir,
                    Err(failure) => {
                        // A sequence calling itself through call lists is refused here.
                        for error in &failure.errors {
                            assert_eq!(error.code.as_str(), "sequence_cycle", "{error}");
                        }
                        continue;
                    }
                };
                let cut = ir.table.rows.values().any(has_cut)
                    || ir.table.held.values().flatten().any(has_cut);
                match run(actions.clone(), pipelines.clone()) {
                    Ok(_) => {
                        assert!(!cut, "a call is cut in definitions that load: {actions}");
                        loaded += 1;
                    }
                    Err(failure) => {
                        for error in &failure.errors {
                            assert_eq!(error.code.as_str(), "invocation_cycle", "{error}");
                        }
                        refused += 1;
                    }
                }
            }
        }
    }
    assert!(
        loaded > 0 && refused > 0,
        "{loaded} loaded, {refused} refused"
    );
}
