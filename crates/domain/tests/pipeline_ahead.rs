//! Whether an agent call lies ahead of a run's active frames, over programs the loader compiles.

#![cfg(test)]

use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::pipeline::load::{
    CompiledProgram, DocumentSet, LoadContext, LoadInput, compile,
};
use mintswarm_domain::pipeline::{ActiveFrame, CallPath, agent_call_ahead};
use serde_json::{Value, json};

const FILE: &str = "pipelines/a.yaml";

/// The program of one pipeline `p` running `calls`, with the agent action `work`, the human
/// action `ask`, the approval `approve`, the command action `check` and `actions` besides.
fn program(calls: Value, actions: Value) -> CompiledProgram {
    let mut all = json!({
        "work": { "impl": { "kind": "agent", "agent": "g" } },
        "ask": {
            "impl": { "kind": "human", "who": { "action": "approve_plan" }, "prompt": "Look" },
            "outcomes": ["done"],
        },
        "approve": {
            "impl": {
                "kind": "human",
                "who": { "action": "approve_plan" },
                "prompt": "Approve?",
                "approves": ["approve"],
            },
            "outcomes": ["approve", "change"],
        },
        "check": {
            "impl": { "kind": "command", "argv": ["true"], "exit_codes": { "0": "done" } },
        },
    });
    if let (Some(all), Value::Object(more)) = (all.as_object_mut(), actions) {
        all.extend(more);
    }
    let document = json!({
        "version": 1,
        "agents": { "g": {} },
        "actions": all,
        "pipelines": {
            "p": {
                "trigger": { "issue": { "type": "Task" } },
                "state": "implementing",
                "calls": calls,
            },
        },
    });
    let project = DocumentSet {
        documents: vec![(FILE.to_owned(), document)],
        listing: [(FILE.to_owned(), sha256_hex(FILE.as_bytes()))].into(),
        contents: Default::default(),
    };
    let input = LoadInput {
        project,
        packs: vec![],
    };
    let context = LoadContext::default().with_tracker_actions(["approve_plan"]);
    compile(input, &context).unwrap_or_else(|errors| panic!("{errors:#?}"))
}

fn at(path: &str, position: usize) -> ActiveFrame {
    ActiveFrame {
        path: CallPath::parse(path).expect("a call path"),
        position,
    }
}

#[test]
fn an_agent_call_later_in_the_frame_is_ahead() {
    let program = program(
        json!([{ "call": "ask" }, { "call": "check" }, { "call": "work" }]),
        json!({}),
    );
    assert!(agent_call_ahead(&program, &[at("p", 0)]));
    assert!(
        agent_call_ahead(&program, &[at("p", 2)]),
        "the current call"
    );
}

#[test]
fn an_agent_call_inside_a_later_sequence_call_is_ahead() {
    let program = program(
        json!([{ "call": "ask" }, { "call": "inner" }]),
        json!({
            "inner": { "impl": { "kind": "sequence", "calls": [
                { "call": "check" }, { "call": "work" },
            ] } },
        }),
    );
    assert!(agent_call_ahead(&program, &[at("p", 0)]));
    assert!(agent_call_ahead(&program, &[at("p", 1), at("p/inner", 0)]));
    assert!(
        !agent_call_ahead(&program, &[at("p", 1), at("p/inner", 2)]),
        "the running sequence is not entered again from its start"
    );
}

#[test]
fn an_agent_call_behind_a_restart_of_an_approvals_change_route_is_ahead() {
    let program = program(
        json!([
            { "call": "work", "rounds": [{ "from": "approve", "max": 2, "exceeded": ["stop"] }] },
            { "call": "approve", "outcome": { "change": [{ "restart": "work" }] } },
            { "call": "check" },
        ]),
        json!({}),
    );
    assert!(agent_call_ahead(&program, &[at("p", 1)]));
    assert!(!agent_call_ahead(&program, &[at("p", 2)]));
}

#[test]
fn only_human_and_command_calls_left_are_no_agent_call_ahead() {
    let program = program(
        json!([
            { "call": "work" },
            { "call": "ask" },
            { "call": "check" },
            { "call": "approve" },
        ]),
        json!({}),
    );
    assert!(!agent_call_ahead(&program, &[at("p", 1)]));
    assert!(agent_call_ahead(&program, &[at("p", 0)]));
}

#[test]
fn no_active_frame_has_no_agent_call_ahead() {
    let program = program(json!([{ "call": "work" }]), json!({}));
    assert!(!agent_call_ahead(&program, &[]));
    assert!(
        !agent_call_ahead(&program, &[at("q", 0)]),
        "a frame the program does not have"
    );
}
