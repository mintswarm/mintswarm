//! The pipeline loader's phase 7: definite assignment and revision position over every path the
//! routing gives, template placeholders and `required_when`, cross-run refs judged in each
//! candidate origin that reaches their provider, and the per-exit assigned sets kept in the
//! assignment table.
//!
//! These tests load through `Driver::through(Phase::ASSIGNMENT)`, so that later phases never
//! judge them.

#![cfg(test)]

use std::collections::BTreeSet;

use mintswarm_domain::pipeline::load::{
    Direction, DocumentSet, Driver, Ir, LoadContext, LoadError, LoadErrorCode, LoadFailure,
    LoadInput, Phase, SourceFile,
};
use mintswarm_domain::pipeline::{ArtefactRef, CallPath, Name, Outcome};
use serde_json::{Value, json};

const FILE: &str = "pipelines/a.yaml";

/// A one-document project, [`FILE`], with the agent `g`, the kinds `plan` and `notes`, `actions`
/// and `pipelines`.
fn definitions(actions: Value, pipelines: Value) -> DocumentSet {
    let document = json!({
        "version": 1,
        "agents": { "g": {} },
        "artefacts": { "plan": {}, "notes": {} },
        "actions": actions,
        "pipelines": pipelines,
    });
    DocumentSet {
        documents: vec![(FILE.to_owned(), document)],
        listing: [(FILE.to_owned(), "0".repeat(64))].into(),
        contents: Default::default(),
    }
}

/// Loads `actions` and `pipelines` through phase 7.
fn run(actions: Value, pipelines: Value) -> Result<Ir, LoadFailure> {
    Driver::through(Phase::ASSIGNMENT).run(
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

/// The one error of a load of `actions` and `pipelines`, which must stop in phase 7 with it, in
/// [`FILE`], of `code` at `path`.
fn fails(actions: Value, pipelines: Value, code: LoadErrorCode, path: &str) -> LoadError {
    let failure = run(actions, pipelines).expect_err("the load fails");
    assert_eq!(failure.phase, Phase::ASSIGNMENT, "{failure}");
    assert_eq!(failure.errors.len(), 1, "{failure}");
    let error = failure.errors[0].clone();
    assert_eq!(error.code, code, "{error}");
    assert_eq!(error.file, SourceFile::project(FILE), "{error}");
    assert_eq!(error.call_path.to_string(), path, "{error}");
    error
}

/// [`fails`] with `unassigned_input` in pipeline `p`, at `path`, naming `reference`.
fn unassigned(actions: Value, pipelines: Value, path: &str, reference: &str) {
    let error = fails(actions, pipelines, LoadErrorCode::UnassignedInput, path);
    assert_eq!(error.entry.as_ref().unwrap().to_string(), "pipeline p");
    assert!(error.message.contains(&format!("`{reference}`")), "{error}");
}

/// A pipeline triggered by a Task, running `calls`.
fn pipeline(calls: Value) -> Value {
    json!({ "trigger": { "issue": { "type": "Task" } }, "calls": calls })
}

/// A pipeline triggered by a failed check on a PR, running `calls`.
fn recovery(calls: Value) -> Value {
    json!({
        "trigger": { "pr": { "head": "mintswarm/*", "events": ["checks_failed"] } },
        "calls": calls,
    })
}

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

/// The actions most tests share: `w` writes a plan and may answer `unchanged`; `r` reads a
/// plan; `o` reads one optionally; `gate` returns `go` or `jump`.
fn actions() -> Value {
    json!({
        "w": agent(json!({ "outputs": { "plan": "plan" }, "outcomes": ["written", "unchanged"] })),
        "r": agent(json!({ "inputs": { "plan": "plan" } })),
        "o": agent(json!({ "inputs": { "plan": { "kind": "plan", "optional": true } } })),
        "gate": agent(json!({ "outcomes": ["go", "jump"] })),
        "chk": agent(json!({ "outputs": { "notes": "notes" }, "outcomes": ["pass", "fail"] })),
        "cap": {
            "impl": { "kind": "human", "who": { "action": "approve_pr" }, "prompt": "Cap" },
            "inputs": { "findings": "notes" },
            "outcomes": ["continue", "accept"],
            "outcome": { "continue": ["do_step"], "accept": ["skip"] },
        },
        "ask": {
            "impl": { "kind": "human", "who": { "action": "approve_pr" }, "prompt": "Ask" },
            "outputs": { "plan": "plan" },
        },
    })
}

/// `actions()` with `extra` added.
fn with(extra: Value) -> Value {
    let mut all = actions();
    for (key, value) in extra.as_object().unwrap() {
        all[key] = value.clone();
    }
    all
}

#[test]
fn an_ordinary_skip_leaves_the_root_s_outputs_unassigned() {
    let calls = json!([
        { "call": "w", "outcome": { "unchanged": ["skip"] } },
        { "call": "r", "with": { "plan": "w:plan" } },
    ]);
    unassigned(actions(), json!({ "p": pipeline(calls) }), "p/r", "w:plan");
}

#[test]
fn a_skip_to_over_the_producer_leaves_it_unassigned() {
    let calls = json!([
        { "call": "gate", "outcome": { "jump": [{ "skip_to": "r" }] } },
        { "call": "w" },
        { "call": "r", "with": { "plan": "w:plan" } },
    ]);
    unassigned(actions(), json!({ "p": pipeline(calls) }), "p/r", "w:plan");
}

#[test]
fn a_status_handler_ending_in_a_control_leaves_the_outputs_absent() {
    let calls = json!([
        { "call": "gate" },
        { "call": "w", "on_status": { "failed": [{ "skip_to": "r" }] } },
        { "call": "r", "with": { "plan": "w:plan" } },
    ]);
    unassigned(actions(), json!({ "p": pipeline(calls) }), "p/r", "w:plan");
}

#[test]
fn a_timeout_chain_ending_in_a_control_leaves_the_human_outputs_absent() {
    let calls = json!([
        { "call": "ask", "timeouts": [{ "after": "1d", "then": ["skip"] }] },
        { "call": "r", "with": { "plan": "ask:plan" } },
    ]);
    unassigned(
        actions(),
        json!({ "p": pipeline(calls) }),
        "p/r",
        "ask:plan",
    );
}

#[test]
fn a_sequence_exit_produces_only_what_is_assigned_there() {
    let extra = json!({
        "s": sequence(
            json!([
                { "call": "gate", "outcome": { "jump": [{ "exit": "early" }] } },
                { "call": "w" },
            ]),
            json!({ "outputs": { "plan": { "kind": "plan", "from": "w:plan" } } }),
        ),
    });
    let calls = json!([
        { "call": "s", "outcome": { "early": [] } },
        { "call": "r", "with": { "plan": "s:plan" } },
    ]);
    unassigned(
        with(extra),
        json!({ "p": pipeline(calls) }),
        "p/r",
        "s:plan",
    );
}

#[test]
fn an_optional_output_binds_only_an_optional_input() {
    let extra = json!({
        "maybe": agent(json!({ "outputs": { "plan": { "kind": "plan", "optional": true } } })),
    });
    let calls = json!([
        { "call": "maybe" },
        { "call": "r", "with": { "plan": "maybe:plan" } },
    ]);
    unassigned(
        with(extra.clone()),
        json!({ "p": pipeline(calls) }),
        "p/r",
        "maybe:plan",
    );
    let calls = json!([
        { "call": "maybe" },
        { "call": "o", "with": { "plan": "maybe:plan" } },
    ]);
    loads(with(extra), json!({ "p": pipeline(calls) }));
}

/// `rw` writes a plan required when its optional `seed` is bound.
fn required_when() -> Value {
    with(json!({
        "rw": agent(json!({
            "inputs": { "seed": { "kind": "plan", "optional": true } },
            "outputs": { "plan": { "kind": "plan", "required_when": "seed" } },
        })),
    }))
}

#[test]
fn a_required_when_output_is_optional_while_its_input_is_unbound() {
    let calls = json!([
        { "call": "rw" },
        { "call": "r", "with": { "plan": "rw:plan" } },
    ]);
    unassigned(
        required_when(),
        json!({ "p": pipeline(calls) }),
        "p/r",
        "rw:plan",
    );
    let calls = json!([
        { "call": "rw" },
        { "call": "o", "with": { "plan": "rw:plan" } },
    ]);
    loads(required_when(), json!({ "p": pipeline(calls) }));
}

#[test]
fn a_required_when_output_is_required_while_its_input_is_bound() {
    let calls = json!([
        { "call": "w" },
        { "call": "rw", "with": { "seed": "w:plan" } },
        { "call": "r", "with": { "plan": "rw:plan" } },
    ]);
    loads(required_when(), json!({ "p": pipeline(calls) }));
}

#[test]
fn a_required_when_naming_no_input_is_refused() {
    let extra = json!({
        "bad": agent(json!({ "outputs": { "plan": { "kind": "plan", "required_when": "nope" } } })),
    });
    let error = fails(
        with(extra),
        json!({ "p": pipeline(json!([{ "call": "bad" }])) }),
        LoadErrorCode::UnknownRequiredWhen,
        "",
    );
    assert_eq!(error.entry.as_ref().unwrap().to_string(), "action bad");
    assert!(error.message.contains("`nope`"));
}

#[test]
fn a_before_hook_reading_its_own_call_s_output_is_a_backward_reference() {
    let calls = json!([
        { "call": "w", "before": [{ "call": "r", "with": { "plan": "w:plan" } }] },
    ]);
    unassigned(
        actions(),
        json!({ "p": pipeline(calls) }),
        "p/w/r",
        "w:plan",
    );
}

#[test]
fn an_optional_sequence_input_binds_only_an_optional_input() {
    let extra = json!({
        "s": sequence(
            json!([{ "call": "r", "with": { "plan": "$in.seed" } }]),
            json!({ "inputs": { "seed": { "kind": "plan", "optional": true } } }),
        ),
    });
    let error = fails(
        with(extra),
        json!({ "p": pipeline(json!([{ "call": "s" }])) }),
        LoadErrorCode::UnassignedInput,
        "p/s/r",
    );
    assert_eq!(error.entry.as_ref().unwrap().to_string(), "action s");
    assert!(error.message.contains("`$in.seed`"), "{error}");
}

#[test]
fn a_backward_reference_binds_only_an_optional_input() {
    let calls = json!([
        { "call": "r", "with": { "plan": "w:plan" }, "rounds": [{ "from": "w", "max": 1, "exceeded": ["stop"] }] },
        { "call": "w", "outcome": { "unchanged": [{ "restart": "r" }] } },
    ]);
    unassigned(actions(), json!({ "p": pipeline(calls) }), "p/r", "w:plan");
}

#[test]
fn an_optional_input_that_no_path_produces_is_refused() {
    let calls = json!([
        { "call": "o", "with": { "plan": "w:plan" } },
        { "call": "w" },
    ]);
    let error = fails(
        actions(),
        json!({ "p": pipeline(calls) }),
        LoadErrorCode::UnproducedInput,
        "p/o",
    );
    assert!(error.message.contains("`w:plan`"), "{error}");
}

#[test]
fn a_template_placeholder_is_a_binding() {
    let calls = json!([
        { "call": "gate", "outcome": { "jump": [{ "skip_to": "post_comment" }] } },
        { "call": "w" },
        { "call": "post_comment", "with": { "body": { "template": "See {w:plan}" } } },
    ]);
    unassigned(
        actions(),
        json!({ "p": pipeline(calls) }),
        "p/post_comment",
        "w:plan",
    );
    let calls = json!([
        { "call": "w" },
        { "call": "post_comment", "with": { "body": { "template": "See {w:nope}" } } },
    ]);
    let error = fails(
        actions(),
        json!({ "p": pipeline(calls) }),
        LoadErrorCode::UnknownReference,
        "p/post_comment",
    );
    assert!(error.message.contains("`{w:nope}`"), "{error}");
}

#[test]
fn after_hooks_and_outcome_chains_read_their_call_s_own_output() {
    let calls = json!([
        {
            "call": "w",
            "after": [{ "call": "publish", "with": { "artefact": "w:plan" } }],
            "outcome": { "written": [{ "call": "r", "with": { "plan": "w:plan" } }] },
        },
    ]);
    let ir = loads(actions(), json!({ "p": pipeline(calls) }));
    let reads = &ir.assignment.frames[&path("p")].reads;
    assert!(
        reads
            .iter()
            .all(|read| read.direction == Direction::Forward),
        "{reads:?}"
    );
    assert_eq!(reads.len(), 2, "{reads:?}");
}

/// `w` guarded against restarts from `chk`, whose `fail` restarts it; `hook` is `w`'s `before`.
fn restarted(hook: Value) -> Value {
    json!([
        {
            "call": "w",
            "before": hook,
            "rounds": [{ "from": "chk", "max": 2, "exceeded": ["stop"] }],
        },
        { "call": "chk", "outcome": { "fail": [{ "restart": "w" }] } },
    ])
}

#[test]
fn feedback_on_an_optional_input_passes_with_a_guarded_restart() {
    let hook = json!([{ "call": "o", "with": { "plan": "w:plan" } }]);
    let ir = loads(actions(), json!({ "p": pipeline(restarted(hook)) }));
    let reads = &ir.assignment.frames[&path("p")].reads;
    assert_eq!(reads.len(), 1, "{reads:?}");
    assert_eq!(reads[0].direction, Direction::Backward);
    assert_eq!(reads[0].reader, path("p/w/o"));

    let extra = json!({
        "fw": agent(json!({
            "inputs": { "findings": { "kind": "notes", "optional": true } },
            "outputs": { "plan": "plan" },
        })),
    });
    let calls = json!([
        {
            "call": "fw",
            "with": { "findings": "chk:notes" },
            "rounds": [{ "from": "chk", "max": 2, "exceeded": ["stop"] }],
        },
        { "call": "chk", "outcome": { "fail": [{ "restart": "fw" }] } },
    ]);
    loads(with(extra), json!({ "p": pipeline(calls) }));
}

#[test]
fn an_exceeded_chain_reads_its_issuing_call_s_output_and_accepts_with_skip() {
    let calls = json!([
        {
            "call": "w",
            "rounds": [{ "from": "chk", "max": 1, "exceeded": [
                { "call": "cap", "with": { "findings": "chk:notes" } },
            ] }],
        },
        { "call": "chk", "outcome": { "fail": [{ "restart": "w" }] } },
        { "call": "r", "with": { "plan": "w:plan" } },
    ]);
    let ir = loads(actions(), json!({ "p": pipeline(calls) }));
    let reads = &ir.assignment.frames[&path("p")].reads;
    let cap = reads
        .iter()
        .find(|read| read.reader == path("p/w/cap"))
        .expect("the exceeded chain's read is recorded");
    assert_eq!(cap.direction, Direction::Forward);
}

#[test]
fn a_chain_call_then_skip_to_carries_the_root_s_outputs() {
    let extra = json!({
        "merge_it": agent(json!({ "outputs": { "plan": "plan" }, "outcomes": ["clean", "conflicts"] })),
    });
    let calls = json!([
        { "call": "merge_it", "outcome": { "clean": ["push", { "skip_to": "r" }] } },
        { "call": "gate" },
        { "call": "r", "with": { "plan": "merge_it:plan" } },
    ]);
    loads(with(extra), json!({ "p": pipeline(calls) }));
}

#[test]
fn an_on_status_restart_whose_target_produces_again_passes() {
    let calls = json!([
        { "call": "w", "rounds": [{ "from": "gate", "max": 1, "exceeded": ["stop"] }] },
        { "call": "gate", "on_status": { "failed": [{ "restart": "w" }] } },
        { "call": "r", "with": { "plan": "w:plan" } },
    ]);
    loads(actions(), json!({ "p": pipeline(calls) }));
}

#[test]
fn a_skip_to_over_a_producer_bound_to_an_optional_input_passes() {
    let calls = json!([
        { "call": "gate", "outcome": { "jump": [{ "skip_to": "o" }] } },
        { "call": "w" },
        { "call": "o", "with": { "plan": "w:plan" } },
    ]);
    loads(actions(), json!({ "p": pipeline(calls) }));
}

#[test]
fn a_restart_makes_a_forward_reference_stale_until_its_producer_runs_again() {
    // The first pass jumps from `start` over `revise` to `w`. `chk`'s `fail` restarts `revise`,
    // whose `jump` skips `w` in the new pass: `w`'s plan of the first pass is stale at `r`.
    let calls = json!([
        { "call": "gate", "as": "start", "outcome": { "default": [{ "skip_to": "w" }] } },
        {
            "call": "gate",
            "as": "revise",
            "outcome": { "jump": [{ "skip_to": "r" }] },
            "rounds": [{ "from": "chk", "max": 1, "exceeded": ["stop"] }],
        },
        { "call": "w" },
        { "call": "chk", "outcome": { "fail": [{ "restart": "revise" }] } },
        { "call": "r", "with": { "plan": "w:plan" } },
    ]);
    unassigned(actions(), json!({ "p": pipeline(calls) }), "p/r", "w:plan");
}

#[test]
fn an_output_above_a_restart_s_target_stays_current() {
    let calls = json!([
        { "call": "w", "as": "first" },
        {
            "call": "gate",
            "outcome": { "jump": [{ "skip_to": "r" }] },
            "rounds": [{ "from": "chk", "max": 1, "exceeded": ["stop"] }],
        },
        { "call": "w" },
        { "call": "chk", "outcome": { "fail": [{ "restart": "gate" }] } },
        { "call": "r", "with": { "plan": "first:plan" } },
    ]);
    loads(actions(), json!({ "p": pipeline(calls) }));
}

#[test]
fn a_sequence_keeps_its_assigned_set_per_exit() {
    let extra = json!({
        "s": sequence(
            json!([
                { "call": "gate", "outcome": { "jump": [{ "exit": "early" }] } },
                { "call": "w" },
            ]),
            json!({ "outputs": { "plan": { "kind": "plan", "from": "w:plan" } } }),
        ),
    });
    let calls = json!([{ "call": "s", "outcome": { "early": [] } }]);
    let ir = loads(with(extra), json!({ "p": pipeline(calls) }));
    let frame = &ir.assignment.frames[&path("p/s")];
    let done = &frame.exits[&Outcome::parse("done").unwrap()];
    assert_eq!(done.declared, BTreeSet::from([name("plan")]));
    assert!(done.produced.contains(&(path("p/s/w"), name("plan"))));
    let early = &frame.exits[&Outcome::parse("early").unwrap()];
    assert!(early.declared.is_empty());
    assert!(!early.produced.contains(&(path("p/s/w"), name("plan"))));
    let root = &ir.assignment.frames[&path("p")];
    assert!(root.exits.contains_key(&Outcome::parse("done").unwrap()));
}

/// The sequence `s`: `gate` may `exit` before `w` writes its plan, and its `rewind` chain is
/// `rewind`.
fn rewound(rewind: Value) -> Value {
    with(json!({
        "s": sequence(
            json!([
                { "call": "gate", "outcome": { "jump": [{ "exit": "early" }] } },
                { "call": "w" },
            ]),
            json!({ "rewind": rewind }),
        ),
    }))
}

#[test]
fn a_rewind_chain_reads_its_call_list_backward() {
    let calls = json!([{ "call": "s", "outcome": { "early": [] } }]);
    let error = fails(
        rewound(json!([{ "call": "r", "with": { "plan": "w:plan" } }])),
        json!({ "p": pipeline(calls.clone()) }),
        LoadErrorCode::UnassignedInput,
        "p/s/r",
    );
    assert_eq!(error.entry.as_ref().unwrap().to_string(), "action s");
    assert!(error.message.contains("`w:plan`"), "{error}");
    let ir = loads(
        rewound(json!([{ "call": "o", "with": { "plan": "w:plan" } }])),
        json!({ "p": pipeline(calls) }),
    );
    let reads = &ir.assignment.frames[&path("p")].reads;
    assert!(
        reads
            .iter()
            .any(|read| read.reader == path("p/s/o") && read.direction == Direction::Backward),
        "{reads:?}"
    );
}

#[test]
fn a_rewind_chain_s_controls_add_no_path() {
    let extra = json!({
        "undo": agent(json!({
            "outputs": { "plan": "plan" },
            "rewind": [{ "call": "gate", "outcome": { "jump": ["skip"] } }] })),
    });
    let calls = json!([
        { "call": "undo" },
        { "call": "r", "with": { "plan": "undo:plan" } },
    ]);
    loads(with(extra), json!({ "p": pipeline(calls) }));
}

#[test]
fn a_limit_chain_placeholder_names_nothing() {
    let mut p = pipeline(json!([{ "call": "w" }]));
    p["trigger"]["limit"] = json!({
        "per": "pr", "group": "g", "max": 1,
        "exceeded": [{ "call": "post_comment", "with": { "body": { "template": "See {w:plan}" } } }],
    });
    let error = fails(
        actions(),
        json!({ "p": p }),
        LoadErrorCode::UnknownReference,
        "p/post_comment",
    );
    assert!(error.message.contains("`{w:plan}`"), "{error}");
}

#[test]
fn a_rewind_chain_reads_what_abandoned_paths_produce() {
    let extra = json!({
        "s": sequence(
            json!([
                { "call": "w" },
                { "call": "gate", "outcome": { "default": ["stop"] } },
            ]),
            json!({ "rewind": [{ "call": "o", "with": { "plan": "w:plan" } }] }),
        ),
    });
    loads(
        with(extra),
        json!({ "p": pipeline(json!([{ "call": "s" }])) }),
    );
}

/// The pipeline `p` running `w`, its limit chain `exceeded`.
fn limited(exceeded: Value) -> Value {
    let mut p = pipeline(json!([{ "call": "w" }]));
    p["trigger"]["limit"] = json!({ "per": "pr", "group": "g", "max": 1, "exceeded": exceeded });
    p
}

#[test]
fn a_placeholder_below_a_limit_chain_call_names_nothing() {
    let exceeded = json!([{ "call": "gate", "outcome": { "default": [
        { "call": "post_comment", "with": { "body": { "template": "See {w:plan}" } } },
    ] } }]);
    fails(
        actions(),
        json!({ "p": limited(exceeded) }),
        LoadErrorCode::UnknownReference,
        "p/gate/post_comment",
    );
    let extra = json!({
        "x": agent(json!({ "after": [
            { "call": "post_comment", "with": { "body": { "template": "See {nope:plan}" } } },
        ] })),
    });
    let error = fails(
        with(extra),
        json!({ "p": limited(json!(["x"])) }),
        LoadErrorCode::UnknownReference,
        "p/x/post_comment",
    );
    assert_eq!(error.entry.as_ref().unwrap().to_string(), "action x");
}

#[test]
fn a_human_prompt_placeholder_naming_no_input_is_refused() {
    let extra = json!({
        "asking": {
            "impl": { "kind": "human", "who": { "action": "approve_pr" }, "prompt": "See {$in.nope}" },
        },
    });
    let error = fails(
        with(extra),
        json!({ "p": pipeline(json!([{ "call": "asking" }])) }),
        LoadErrorCode::UnknownReference,
        "",
    );
    assert_eq!(error.entry.as_ref().unwrap().to_string(), "action asking");
    assert!(error.message.contains("`{$in.nope}`"), "{error}");
}

#[test]
fn held_instances_at_one_path_share_a_joined_entry() {
    let extra = json!({
        "s": sequence(
            json!([
                { "call": "gate", "outcome": { "jump": [{ "exit": "early" }] } },
                { "call": "w" },
            ]),
            json!({ "outputs": { "plan": { "kind": "plan", "from": "w:plan" } } }),
        ),
    });
    let calls = json!([
        { "call": "gate", "outcome": {
            "go": [{ "call": "s", "outcome": { "early": [] } }],
            "jump": [{ "call": "s", "outcome": { "early": ["stop"] } }],
        } },
    ]);
    let ir = loads(with(extra), json!({ "p": pipeline(calls) }));
    let frame = &ir.assignment.frames[&path("p/gate/s")];
    let done = &frame.exits[&Outcome::parse("done").unwrap()];
    assert_eq!(done.declared, BTreeSet::from([name("plan")]));
    assert!(frame.exits.contains_key(&Outcome::parse("early").unwrap()));
}

// ── Cross-run refs ──────────────────────────────────────────────────────────────────────────

/// The pipeline `p`, run on a PR, binding `origin_run` `ref` to `r`'s plan.
fn reader(reference: &str) -> Value {
    recovery(json!([
        { "call": "r", "with": { "plan": { "provided": "origin_run", "ref": reference } } },
    ]))
}

/// An `open_draft_pr` call whose body is a fixed text.
fn draft() -> Value {
    json!({ "call": "open_draft_pr", "with": { "body": { "template": "Draft" } } })
}

#[test]
fn a_cross_run_ref_one_candidate_leaves_unproduced_names_that_origin() {
    let pipelines = json!({
        "p": reader("w:plan"),
        "current": pipeline(json!([{ "call": "w" }, draft()])),
        "older": pipeline(json!([
            { "call": "gate", "outcome": { "jump": [{ "skip_to": "open_draft_pr" }] } },
            { "call": "w" },
            draft(),
        ])),
    });
    let error = fails(
        actions(),
        pipelines,
        LoadErrorCode::CrossRunUnassigned,
        "p/r",
    );
    assert!(error.message.contains("`older`"), "{error}");
    assert!(!error.message.contains("`current`"), "{error}");
    assert_eq!(
        error.related,
        [(SourceFile::project(FILE), path("older"))],
        "{error}"
    );
}

/// The sequence `s`: `gate` may jump to `push`, then `w` writes a plan, and `push`'s `after`
/// hook opens the draft PR; `s` outputs `w`'s plan.
fn nested() -> Value {
    with(json!({
        "s": sequence(
            json!([
                { "call": "gate", "outcome": { "jump": [{ "skip_to": "push" }] } },
                { "call": "w" },
                { "call": "push", "after": [draft()] },
            ]),
            json!({ "outputs": { "plan": { "kind": "plan", "from": "w:plan" } } }),
        ),
        "t": sequence(
            json!([
                { "call": "w" },
                { "call": "push", "after": [draft()] },
            ]),
            json!({ "outputs": { "plan": { "kind": "plan", "from": "w:plan" } } }),
        ),
    }))
}

#[test]
fn a_ref_to_the_sequence_call_holding_the_open_draft_pr_is_refused() {
    let pipelines = json!({
        "p": reader("t:plan"),
        "origin": pipeline(json!([{ "call": "t" }])),
    });
    let error = fails(
        nested(),
        pipelines,
        LoadErrorCode::CrossRunUnassigned,
        "p/r",
    );
    assert!(error.message.contains("`origin`"), "{error}");
}

#[test]
fn an_inner_ref_path_whose_producer_can_be_jumped_is_refused() {
    let pipelines = json!({
        "p": reader("s/w:plan"),
        "origin": pipeline(json!([{ "call": "s" }])),
    });
    fails(
        nested(),
        pipelines,
        LoadErrorCode::CrossRunUnassigned,
        "p/r",
    );
}

#[test]
fn an_inner_ref_path_produced_before_the_nested_open_draft_pr_passes() {
    let pipelines = json!({
        "p": reader("t/w:plan"),
        "origin": pipeline(json!([{ "call": "t" }])),
    });
    loads(nested(), pipelines);
}

#[test]
fn a_root_ref_assigned_before_a_sequence_that_opens_the_pr_passes() {
    let pipelines = json!({
        "p": reader("w:plan"),
        "origin": pipeline(json!([{ "call": "w" }, { "call": "t", "as": "implement" }])),
    });
    let ir = loads(nested(), pipelines);
    let origin = &ir.assignment.frames[&path("origin")];
    assert!(origin.reaches_open_draft_pr);
    assert!(!origin.reaches_rematch);
}

#[test]
fn a_candidate_whose_open_draft_pr_is_unreachable_is_dropped() {
    let pipelines = json!({
        "p": reader("w:plan"),
        "origin": pipeline(json!([
            { "call": "w", "outcome": { "default": ["stop"] } },
            draft(),
        ])),
    });
    let error = fails(actions(), pipelines, LoadErrorCode::CrossRunRef, "p/r");
    assert!(error.message.contains("`origin_run`"), "{error}");
}

#[test]
fn a_pipeline_reaching_only_a_rematch_is_no_origin_run_candidate() {
    let pipelines = json!({
        "p": reader("w:plan"),
        "origin": pipeline(json!([
            { "call": "w", "outcome": { "default": ["rematch"] } },
            draft(),
        ])),
    });
    let error = fails(
        actions(),
        pipelines.clone(),
        LoadErrorCode::CrossRunRef,
        "p/r",
    );
    assert!(error.message.contains("`origin_run`"), "{error}");
    let ir = run(actions(), json!({ "origin": pipelines["origin"].clone() }))
        .unwrap_or_else(|failure| panic!("{failure}"));
    let origin = &ir.assignment.frames[&path("origin")];
    assert!(origin.reaches_rematch);
    assert!(!origin.reaches_open_draft_pr);
}

/// The candidate `origin`: `gate` may jump `w` before the PR opens.
fn jumping_origin() -> Value {
    pipeline(json!([
        { "call": "gate", "outcome": { "jump": [{ "skip_to": "open_draft_pr" }] } },
        { "call": "w" },
        draft(),
    ]))
}

#[test]
fn a_limit_chain_cross_run_ref_is_judged() {
    let mut p = recovery(json!([{ "call": "gate" }]));
    p["trigger"]["limit"] = json!({
        "per": "pr", "group": "g", "max": 1,
        "exceeded": [{ "call": "r", "with": { "plan": { "provided": "origin_run", "ref": "w:plan" } } }],
    });
    let error = fails(
        actions(),
        json!({ "p": p, "origin": jumping_origin() }),
        LoadErrorCode::CrossRunUnassigned,
        "p/r",
    );
    assert!(error.message.contains("`origin`"), "{error}");
}

#[test]
fn an_open_draft_pr_whose_before_hook_stops_does_not_reach() {
    let pipelines = json!({
        "p": reader("w:plan"),
        "origin": pipeline(json!([
            { "call": "w" },
            { "call": "open_draft_pr", "with": { "body": { "template": "Draft" } }, "before": ["stop"] },
        ])),
    });
    fails(actions(), pipelines, LoadErrorCode::CrossRunRef, "p/r");
}

#[test]
fn the_reads_record_their_reference() {
    let calls = json!([
        { "call": "w" },
        { "call": "r", "with": { "plan": "w:plan" } },
    ]);
    let ir = loads(actions(), json!({ "p": pipeline(calls) }));
    let read = &ir.assignment.frames[&path("p")].reads[0];
    assert_eq!(read.reader, path("p/r"));
    assert_eq!(read.input, name("plan"));
    assert_eq!(read.reference, ArtefactRef::parse("w:plan").unwrap());
    assert_eq!(read.direction, Direction::Forward);
}

fn path(text: &str) -> CallPath {
    if text.is_empty() {
        return CallPath(Vec::new());
    }
    CallPath::parse(text).unwrap()
}

fn name(text: &str) -> Name {
    Name::parse(text).unwrap()
}
