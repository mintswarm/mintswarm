//! Phase 10, the load report: the lifecycle state every non-sequence call occurrence resolves to,
//! and the `no_state` refusal; the safeguards a pipeline leaves out, "no review before merge" and
//! "no approval before implementation", with one case per edge of the flow graph; and the
//! `check_verdict` call sites whose mode resolves to `dangerously-auto`.
//!
//! These tests load through [`Driver::standard`] without phase 8: several cases leave a call
//! site unreachable on purpose (a `skip_to` past `check_review`, a `stop` before later sites),
//! which phase 8 refuses as `unreachable_call`, while the report's flow is what they test.

#![cfg(test)]

use std::collections::BTreeSet;

use mintswarm_domain::pipeline::load::{
    DocumentSet, Driver, Ir, LoadContext, LoadErrorCode, LoadFailure, LoadInput, LoadReport, Phase,
    Safeguard,
};
use mintswarm_domain::pipeline::{CallPath, Name, SettingRef};
use serde_json::{Value, json};

const FILE: &str = "pipelines/a.yaml";

/// The settings every load uses unless a test says otherwise: the approval knob `x`.
fn settings(mode: &str) -> Value {
    json!({ "approval": { "x": { "mode": mode, "threshold": 80 } } })
}

/// The actions every load holds beside a test's own: the agents `w` and `r`, `make`, which
/// makes a candidate, `code`, which implements, the assessment `assess`, and the human actions
/// `approve`, and `approve_esc`, which declares `escalated`.
fn base_actions() -> Value {
    let agent = json!({ "impl": { "kind": "agent", "agent": "g" } });
    let human = json!({
        "impl": { "kind": "human", "who": { "action": "approve_pr" }, "prompt": "Approve?" },
    });
    let mut human_escalated = human.clone();
    human_escalated["state"] = json!("escalated");
    let mut agent_escalated = agent.clone();
    agent_escalated["state"] = json!("escalated");
    json!({
        "w": agent,
        "r": agent,
        "make": {
            "impl": { "kind": "agent", "agent": "g" },
            "outputs": { "candidate": "candidate" },
        },
        "code": { "impl": { "kind": "agent", "agent": "g" }, "state": "implementing" },
        "assess": {
            "impl": { "kind": "agent", "agent": "g" },
            "outputs": { "verdict": "verdict" },
        },
        "approve": human,
        "approve_esc": human_escalated,
        "agent_esc": agent_escalated,
    })
}

/// Loads `actions`, beside [`base_actions`], and `pipelines` through every phase against
/// `settings`.
fn run_with(settings: Value, actions: Value, pipelines: Value) -> Result<Ir, LoadFailure> {
    let mut all = base_actions();
    for (name, action) in actions.as_object().unwrap() {
        all[name] = action.clone();
    }
    let document = json!({
        "version": 1,
        "agents": { "g": {} },
        "actions": all,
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
    Driver::standard().without(Phase::WELL_FORMED).run(
        LoadInput {
            project,
            packs: Vec::new(),
        },
        &context,
    )
}

fn loads_with(settings: Value, actions: Value, pipelines: Value) -> Ir {
    run_with(settings, actions, pipelines).unwrap_or_else(|failure| panic!("{failure}"))
}

fn loads(actions: Value, pipelines: Value) -> Ir {
    loads_with(settings("judged"), actions, pipelines)
}

/// A pipeline `p` in `in review`, triggered by a Task, running `calls`.
fn only(calls: Value) -> Value {
    json!({ "p": { "trigger": { "issue": { "type": "Task" } }, "state": "in review", "calls": calls } })
}

/// The report of pipeline `p`.
fn report(ir: &Ir) -> &LoadReport {
    &ir.reports[&Name::parse("p").unwrap()]
}

/// The call paths `safeguard` lists as reached in pipeline `p`, empty when it is not left out.
fn listed(ir: &Ir, safeguard: Safeguard) -> Vec<String> {
    report(ir)
        .left_out
        .iter()
        .filter(|left| left.safeguard == safeguard)
        .flat_map(|left| left.reached.iter().map(ToString::to_string))
        .collect()
}

fn no_review(ir: &Ir) -> Vec<String> {
    listed(ir, Safeguard::ReviewBeforeMerge)
}

fn no_approval(ir: &Ir) -> Vec<String> {
    listed(ir, Safeguard::ApprovalBeforeImplementation)
}

/// The states resolved at `at` in pipeline `p`, as written.
fn states(ir: &Ir, at: &str) -> Vec<&'static str> {
    let at = CallPath::parse(at).unwrap();
    report(ir)
        .states
        .iter()
        .filter(|call| call.path == at)
        .map(|call| call.state.state().as_str())
        .collect()
}

fn make() -> Value {
    json!({ "call": "make" })
}

fn merge() -> Value {
    json!({ "call": "merge", "with": { "candidate": "make:candidate" } })
}

fn check_review() -> Value {
    json!({ "call": "check_review", "with": { "subject": { "provided": "pr_diff" } } })
}

/// A `check_verdict` call of `assess`, with `params` beside its assessment.
fn verdict(params: Value) -> Value {
    let mut all = json!({ "assessment": "assess" });
    for (key, value) in params.as_object().unwrap() {
        all[key] = value.clone();
    }
    json!({ "call": "check_verdict", "params": all })
}

/// `site` with `key` set to `value`.
fn with(mut site: Value, key: &str, value: Value) -> Value {
    site[key] = value;
    site
}

// ── States ──────────────────────────────────────────────────────────────────────────────────

#[test]
fn an_action_with_no_state_and_no_enclosing_state_fails_naming_its_call_path() {
    let actions = json!({ "s": { "impl": { "kind": "sequence", "calls": [{ "call": "w" }] } } });
    let pipelines = json!({
        "p": { "trigger": { "issue": { "type": "Task" } }, "calls": [{ "call": "s" }] },
    });
    let failure = run_with(settings("judged"), actions, pipelines).expect_err("the load fails");
    assert_eq!(failure.phase, Phase::REPORT, "{failure}");
    assert_eq!(failure.errors.len(), 1, "{failure}");
    let error = &failure.errors[0];
    assert_eq!(error.code, LoadErrorCode::NoState);
    assert_eq!(error.code.as_str(), "no_state");
    assert_eq!(error.call_path, CallPath::parse("p/s/w").unwrap());
}

#[test]
fn a_state_comes_from_an_outer_sequence_or_the_pipeline() {
    let actions = json!({
        "inner": { "impl": { "kind": "sequence", "calls": [{ "call": "w" }] } },
        "outer": {
            "impl": { "kind": "sequence", "calls": [{ "call": "inner" }] },
            "state": "implementing",
        },
    });
    let pipelines = json!({
        "p": {
            "trigger": { "issue": { "type": "Task" } },
            "state": "planning",
            "calls": [{ "call": "outer" }, { "call": "w" }],
        },
    });
    let ir = loads(actions, pipelines);
    assert_eq!(states(&ir, "p/outer/inner/w"), ["implementing"]);
    assert_eq!(states(&ir, "p/w"), ["planning"]);
    assert!(states(&ir, "p/outer").is_empty(), "a sequence has no state");
    assert!(states(&ir, "p/outer/inner").is_empty());
}

#[test]
fn a_sequence_s_own_hooks_take_the_state_around_its_call() {
    let actions = json!({
        "s": {
            "impl": { "kind": "sequence", "calls": [{ "call": "w" }] },
            "state": "in review",
            "before": ["r"],
        },
    });
    let pipelines = json!({
        "p": {
            "trigger": { "issue": { "type": "Task" } },
            "state": "planning",
            "calls": [{ "call": "s" }],
        },
    });
    let ir = loads(actions, pipelines);
    assert_eq!(states(&ir, "p/s/r"), ["planning"]);
    assert_eq!(states(&ir, "p/s/w"), ["in review"]);
}

#[test]
fn a_row_and_an_own_hook_at_one_path_keep_both_states() {
    let actions = json!({
        "s": {
            "impl": { "kind": "sequence", "calls": [{ "call": "w" }] },
            "state": "in review",
            "after": ["w"],
        },
    });
    let pipelines = json!({
        "p": {
            "trigger": { "issue": { "type": "Task" } },
            "state": "planning",
            "calls": [{ "call": "s" }],
        },
    });
    let ir = loads(actions, pipelines);
    let mut found = states(&ir, "p/s/w");
    found.sort_unstable();
    assert_eq!(found, ["in review", "planning"]);
}

#[test]
fn merge_and_a_human_action_take_their_own_states() {
    let actions = json!({
        "land": {
            "impl": { "kind": "sequence", "calls": [
                make(),
                merge(),
                { "call": "approve" },
                { "call": "approve_esc" },
                { "call": "agent_esc" },
            ] },
            "state": "in review",
        },
    });
    let ir = loads(actions, only(json!([{ "call": "land" }])));
    assert_eq!(states(&ir, "p/land/make"), ["in review"]);
    assert_eq!(states(&ir, "p/land/merge"), ["awaiting merge"]);
    assert_eq!(states(&ir, "p/land/approve"), ["awaiting approval"]);
    assert_eq!(states(&ir, "p/land/approve_esc"), ["escalated"]);
    assert_eq!(states(&ir, "p/land/agent_esc"), ["escalated"]);
}

#[test]
fn every_non_sequence_call_path_has_a_state() {
    let actions = json!({
        "s": {
            "impl": { "kind": "sequence", "calls": [{ "call": "w" }] },
            "state": "implementing",
            "after": ["close_issue"],
        },
    });
    let pipelines = json!({
        "p": {
            "trigger": {
                "pr": { "head": "x/*", "events": ["checks_failed"] },
                "limit": { "per": "pr", "group": "g", "max": 1, "exceeded": ["escalate"] },
            },
            "state": "planning",
            "calls": [
                { "call": "s" },
                {
                    "call": "w",
                    "outcome": { "done": ["commit"] },
                    "after": [{ "call": "s", "as": "held" }],
                },
            ],
        },
    });
    let ir = loads(actions, pipelines);
    let found: BTreeSet<String> = report(&ir)
        .states
        .iter()
        .map(|call| call.path.to_string())
        .collect();
    let expected: BTreeSet<String> = [
        "p/s/w",
        "p/s/close_issue",
        "p/w",
        "p/w/commit",
        "p/w/held/w",
        "p/w/held/close_issue",
        "p/escalate",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(found, expected);
    assert_eq!(states(&ir, "p/escalate"), ["planning"]);
    assert_eq!(states(&ir, "p/w/held/w"), ["implementing"]);
}

// ── No review before merge ──────────────────────────────────────────────────────────────────

#[test]
fn merge_without_a_review_is_listed() {
    let ir = loads(json!({}), only(json!([make(), merge()])));
    assert_eq!(no_review(&ir), ["p/merge"]);
    assert_eq!(
        Safeguard::ReviewBeforeMerge.as_str(),
        "no review before merge"
    );
}

#[test]
fn check_review_before_merge_is_not_listed() {
    let ir = loads(json!({}), only(json!([make(), check_review(), merge()])));
    assert!(no_review(&ir).is_empty(), "{:#?}", report(&ir));
}

#[test]
fn merge_in_a_chain_of_a_nested_call_of_one_action_is_listed() {
    let nested = |chain: Value| {
        json!({
            "call": "w",
            "outcome": { "done": [{ "call": "w", "as": "retry", "outcome": { "done": chain } }] },
        })
    };
    let ir = loads(json!({}), only(json!([make(), nested(json!([merge()]))])));
    assert_eq!(no_review(&ir), ["p/w/retry/merge"]);
    let ir = loads(
        json!({}),
        only(json!([make(), check_review(), nested(json!([merge()]))])),
    );
    assert!(no_review(&ir).is_empty(), "{:#?}", report(&ir));
}

#[test]
fn check_verdict_before_merge_is_not_listed() {
    let ir = loads(
        json!({}),
        only(json!([make(), verdict(json!({})), merge()])),
    );
    assert!(no_review(&ir).is_empty(), "{:#?}", report(&ir));
}

#[test]
fn a_failing_before_hook_skips_check_review() {
    let guarded = with(check_review(), "before", json!(["w"]));
    let guarded = with(guarded, "on_status", json!({ "failed": ["skip"] }));
    let ir = loads(json!({}), only(json!([make(), guarded, merge()])));
    assert_eq!(no_review(&ir), ["p/merge"]);
}

#[test]
fn a_failure_inside_a_sequence_after_its_guard_is_not_listed() {
    let caught = with(
        check_review(),
        "on_status",
        json!({ "failed": ["stop"], "cannot_proceed": ["stop"] }),
    );
    let actions = json!({
        "s": { "impl": { "kind": "sequence", "calls": [caught, { "call": "w" }] } },
    });
    let site = json!({ "call": "s", "on_status": { "failed": ["skip"] } });
    let ir = loads(actions, only(json!([make(), site, merge()])));
    assert!(no_review(&ir).is_empty(), "{:#?}", report(&ir));
}

#[test]
fn a_guard_s_own_failure_does_not_pass_it() {
    let skipped = |guard: Value, handler: Value| with(guard, "on_status", handler);
    for (guard, expected) in [
        (skipped(check_review(), json!({ "failed": ["skip"] })), true),
        (
            skipped(check_review(), json!({ "failed": ["stop"] })),
            false,
        ),
        (
            skipped(verdict(json!({})), json!({ "failed": ["skip"] })),
            true,
        ),
        (
            skipped(
                verdict(json!({})),
                json!({ "cannot_proceed": ["stop"], "failed": ["stop"] }),
            ),
            false,
        ),
    ] {
        let ir = loads(json!({}), only(json!([make(), guard.clone(), merge()])));
        assert_eq!(!no_review(&ir).is_empty(), expected, "{guard}");
    }
}

#[test]
fn a_sequence_s_status_exit_bypasses_the_guards_inside_it() {
    let actions = json!({
        "s": { "impl": { "kind": "sequence", "calls": [check_review()] } },
    });
    let site = json!({ "call": "s", "on_status": { "failed": ["skip"] } });
    let ir = loads(actions.clone(), only(json!([make(), site, merge()])));
    assert_eq!(no_review(&ir), ["p/merge"]);
    let site = json!({ "call": "s", "on_status": { "failed": ["stop"] } });
    let ir = loads(actions, only(json!([make(), site, merge()])));
    assert!(no_review(&ir).is_empty(), "{:#?}", report(&ir));
}

#[test]
fn each_exit_keeps_its_outcome_through_a_sequence_s_after_hooks() {
    let actions = json!({
        "s": {
            "impl": { "kind": "sequence", "calls": [
                { "call": "w", "outcome": { "done": [{ "exit": "bad" }] } },
                check_review(),
            ] },
            "after": ["r"],
        },
    });
    for (route, expected) in [(json!(["stop"]), false), (json!([]), true)] {
        let site = json!({ "call": "s", "outcome": { "bad": route } });
        let ir = loads(actions.clone(), only(json!([make(), site, merge()])));
        assert_eq!(!no_review(&ir).is_empty(), expected, "{route}");
    }
}

#[test]
fn skip_to_past_check_review_is_listed() {
    let jump = json!({ "call": "w", "outcome": { "done": [{ "skip_to": "merge" }] } });
    let ir = loads(
        json!({}),
        only(json!([make(), jump, check_review(), merge()])),
    );
    assert_eq!(no_review(&ir), ["p/merge"]);
}

#[test]
fn a_restart_enters_the_exceeded_chain_of_its_rounds_entry() {
    let cases = [
        (json!(["skip"]), false),
        (json!([{ "skip_to": "merge" }]), true),
        (
            json!([{ "call": "approve", "outcome": { "done": ["do_step"] } }]),
            false,
        ),
    ];
    for (exceeded, expected) in cases {
        let guarded = json!({
            "call": "w",
            "rounds": [{ "from": "r", "max": 1, "exceeded": exceeded }],
        });
        let issuer = json!({ "call": "r", "outcome": { "done": [{ "restart": "w" }] } });
        let ir = loads(
            json!({}),
            only(json!([make(), guarded, issuer, check_review(), merge()])),
        );
        assert_eq!(!no_review(&ir).is_empty(), expected, "{exceeded}");
    }
}

#[test]
fn an_exit_is_routed_at_the_caller() {
    let actions = json!({
        "s": { "impl": { "kind": "sequence", "calls": [
            { "call": "w", "outcome": { "done": [{ "exit": "early" }] } },
            check_review(),
        ] } },
    });
    for (route, expected) in [
        (json!([{ "skip_to": "merge" }]), true),
        (json!([]), true),
        (json!(["stop"]), false),
    ] {
        let site = json!({ "call": "s", "outcome": { "early": route } });
        let ir = loads(actions.clone(), only(json!([make(), site, merge()])));
        assert_eq!(!no_review(&ir).is_empty(), expected, "{route}");
    }
}

#[test]
fn stop_and_rematch_end_the_path() {
    for control in ["stop", "rematch"] {
        let ending = json!({ "call": "w", "outcome": { "done": [control] } });
        let ir = loads(json!({}), only(json!([make(), ending, merge()])));
        assert!(no_review(&ir).is_empty(), "{control}: {:#?}", report(&ir));
    }
}

#[test]
fn merge_in_a_site_after_hook_is_listed() {
    let site = json!({ "call": "w", "after": [merge()] });
    let ir = loads(json!({}), only(json!([make(), site])));
    assert_eq!(no_review(&ir), ["p/w/merge"]);
}

#[test]
fn merge_in_a_timeouts_chain_is_listed() {
    let site = json!({ "call": "approve", "timeouts": [{ "after": "1d", "then": [merge()] }] });
    let ir = loads(json!({}), only(json!([make(), site])));
    assert_eq!(no_review(&ir), ["p/approve/merge"]);
}

#[test]
fn merge_in_an_outcome_chain_is_listed_unless_reviewed_first() {
    let site = json!({ "call": "w", "outcome": { "done": [merge()] } });
    let ir = loads(json!({}), only(json!([make(), site.clone()])));
    assert_eq!(no_review(&ir), ["p/w/merge"]);
    let ir = loads(json!({}), only(json!([make(), check_review(), site])));
    assert!(no_review(&ir).is_empty(), "{:#?}", report(&ir));
}

#[test]
fn merge_inside_a_held_sequence_is_listed() {
    let actions = json!({
        "s": { "impl": { "kind": "sequence", "calls": [make(), merge()] } },
    });
    let site = json!({ "call": "w", "after": ["s"] });
    let ir = loads(actions, only(json!([site])));
    assert_eq!(no_review(&ir), ["p/w/s/merge"]);
}

#[test]
fn merge_in_the_trigger_s_limit_chain_is_listed() {
    let actions = json!({
        "s": { "impl": { "kind": "sequence", "calls": [make(), merge()] } },
    });
    let pipelines = json!({
        "p": {
            "trigger": {
                "pr": { "head": "x/*", "events": ["checks_failed"] },
                "limit": { "per": "pr", "group": "g", "max": 1, "exceeded": ["s"] },
            },
            "state": "in review",
            "calls": [check_review(), { "call": "w" }],
        },
    });
    let ir = loads(actions, pipelines);
    assert_eq!(no_review(&ir), ["p/s/merge"]);
}

// ── No approval before implementation ───────────────────────────────────────────────────────

#[test]
fn an_implementing_call_without_an_approval_is_listed() {
    let ir = loads(json!({}), only(json!([{ "call": "code" }])));
    assert_eq!(no_approval(&ir), ["p/code"]);
    assert_eq!(
        Safeguard::ApprovalBeforeImplementation.as_str(),
        "no approval before implementation"
    );
}

#[test]
fn an_approval_before_it_is_not_listed() {
    let ir = loads(
        json!({}),
        only(json!([{ "call": "approve" }, { "call": "code" }])),
    );
    assert!(no_approval(&ir).is_empty(), "{:#?}", report(&ir));
}

#[test]
fn a_timeout_skip_past_the_approval_is_listed() {
    let waiting = json!({ "call": "approve", "timeouts": [{ "after": "1d", "then": ["skip"] }] });
    let ir = loads(json!({}), only(json!([waiting, { "call": "code" }])));
    assert_eq!(no_approval(&ir), ["p/code"]);
    let waiting =
        json!({ "call": "approve", "timeouts": [{ "after": "1d", "then": ["escalate"] }] });
    let ir = loads(json!({}), only(json!([waiting, { "call": "code" }])));
    assert!(
        no_approval(&ir).is_empty(),
        "the wait goes on: {:#?}",
        report(&ir)
    );
}

#[test]
fn an_approval_that_cannot_proceed_does_not_pass() {
    for (handler, expected) in [
        (json!({ "cannot_proceed": ["skip"] }), true),
        (
            json!({ "cannot_proceed": ["stop"], "failed": ["stop"] }),
            false,
        ),
    ] {
        let approval = json!({ "call": "approve", "on_status": handler });
        let ir = loads(json!({}), only(json!([approval, { "call": "code" }])));
        assert_eq!(!no_approval(&ir).is_empty(), expected, "{handler}");
    }
}

#[test]
fn a_check_verdict_skip_past_the_approval_is_listed() {
    let judged = with(
        verdict(json!({})),
        "outcome",
        json!({ "above_threshold": [{ "skip_to": "code" }] }),
    );
    let ir = loads(
        json!({}),
        only(json!([judged, { "call": "approve" }, { "call": "code" }])),
    );
    assert_eq!(no_approval(&ir), ["p/code"]);
}

#[test]
fn a_human_call_with_another_state_is_no_approval() {
    let ir = loads(
        json!({}),
        only(json!([{ "call": "approve_esc" }, { "call": "code" }])),
    );
    assert_eq!(no_approval(&ir), ["p/code"]);
}

// ── Dangerously-auto ────────────────────────────────────────────────────────────────────────

#[test]
fn dangerously_auto_is_listed_by_call_path() {
    let calls = json!([
        with(
            verdict(json!({ "mode": "dangerously-auto" })),
            "as",
            json!("literal")
        ),
        with(
            verdict(json!({ "mode": "$setting.approval.x.mode" })),
            "as",
            json!("knob")
        ),
        with(verdict(json!({})), "as", json!("bare")),
    ]);
    let listed = |mode: &str| -> Vec<(String, Option<SettingRef>)> {
        let ir = loads_with(settings(mode), json!({}), only(calls.clone()));
        report(&ir)
            .dangerously_auto
            .iter()
            .map(|call| (call.path.to_string(), call.setting.clone()))
            .collect()
    };
    let knob = SettingRef::parse("$setting.approval.x.mode").unwrap();
    assert_eq!(
        listed("dangerously-auto"),
        [
            ("p/knob".to_owned(), Some(knob)),
            ("p/literal".to_owned(), None)
        ]
    );
    assert_eq!(listed("judged"), [("p/literal".to_owned(), None)]);
}
