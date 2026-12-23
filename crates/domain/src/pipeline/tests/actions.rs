//! Agents, custom kinds and actions: the document's examples, the kind-tagged block, unknown
//! keys, the lifecycle `state`, kind names, a custom kind's frontmatter and outcome, and an action's
//! evidence.

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::pipeline::{
    Action, ActionImpl, Agent, CustomKind, EvidenceDecl, EvidenceSubject, FileRef, FrontmatterDecl,
    InputDecl, KindFormat, Kinds, Name, Outcome, ParamDecl, ParamValue, WorkState,
};
use crate::projection::LifecycleState;

fn read<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

fn refused<T: DeserializeOwned + std::fmt::Debug>(value: Value) {
    let result = serde_json::from_value::<T>(value.clone());
    assert!(result.is_err(), "{value} was accepted as {result:?}");
}

fn name(text: &str) -> Name {
    Name::parse(text).unwrap()
}

#[test]
fn document_examples_deserialise() {
    let analyst: Agent = read(json!({
        "model": "opus",
        "fragments": ["@mintswarm/pipeline/agents/analyse.md"],
    }));
    assert_eq!(analyst.model.as_deref(), Some("opus"));
    assert!(matches!(analyst.fragments.as_slice(), [FileRef::Pack(_)]));
    let merge_triager: Agent = read(json!({
        "model": "haiku",
        "fragments": ["@mintswarm/pipeline/agents/merge-triage.md"],
    }));
    assert_eq!(merge_triager.harness, None);
    let tuned: Agent = read(json!({ "harness": "claude", "effort": "high" }));
    assert!(tuned.fragments.is_empty());

    let kind: CustomKind = read(json!({
        "format": "html",
        "template": "pipelines/templates/plan.md",
        "instructions": "@mintswarm/pipeline/kinds/plan.md",
    }));
    assert_eq!(kind.format, KindFormat::Html);
    assert_eq!(read::<CustomKind>(json!({})).format, KindFormat::Markdown);

    let analyse: Action = read(json!({
        "impl": { "kind": "agent", "agent": "analyst" },
        "inputs": { "issue": "issue" },
        "outputs": { "analysis": "analysis" },
    }));
    assert!(matches!(analyse.impl_, ActionImpl::Agent { .. }));

    let run_gates: Action = read(json!({
        "impl": {
            "kind": "command",
            "argv": ["mintswarm-runner", "tool", "run-gates", "--worktree", ".", "--cache", "build/gate-cache"],
            "exit_codes": { "0": "pass", "1": "fail" },
        },
        "outputs": { "report": "gate_report" },
    }));
    let ActionImpl::Command { argv, exit_codes } = &run_gates.impl_ else {
        panic!("not a command: {run_gates:?}");
    };
    assert_eq!(argv.len(), 7);
    assert_eq!(exit_codes.0.len(), 2);

    let approve: Action = read(json!({
        "params": { "action": { "type": "string" } },
        "impl": {
            "kind": "human",
            "who": { "action": "$param.action" },
            "prompt": "This waits for your approval: {$in.subject}",
        },
        "before": [{ "call": "assign", "params": { "reason": "$param.action" } }],
    }));
    assert_eq!(
        approve.params.get(&name("action")),
        Some(&ParamDecl::String {})
    );
    let ActionImpl::Human { who, .. } = &approve.impl_ else {
        panic!("not a human action: {approve:?}");
    };
    assert!(matches!(who.action, ParamValue::Param(_)));
    assert_eq!(approve.before.0.len(), 1);

    let gated_plan: Action = read(json!({
        "params": { "assessment": { "type": "action", "outputs": { "verdict": "verdict" } } },
        "inputs": { "plan": "plan" },
        "impl": {
            "kind": "sequence",
            "calls": [{
                "call": "check_verdict",
                "params": { "assessment": "$param.assessment" },
                "with": { "issue": { "provided": "issue" }, "plan": "$in.plan" },
            }],
        },
    }));
    assert!(matches!(
        gated_plan.params.get(&name("assessment")),
        Some(ParamDecl::Action { outputs }) if outputs.len() == 1
    ));

    let post_cla_state: Action = read(json!({
        "params": { "template": { "type": "string" }, "check": { "type": "string" } },
        "inputs": { "pr": "pull_request", "status": "cla_status" },
        "impl": {
            "kind": "sequence",
            "calls": [
                {
                    "call": "format_template",
                    "params": { "template": "$param.template" },
                    "with": { "pr": "$in.pr", "status": "$in.status" },
                },
                {
                    "call": "post_comment",
                    "params": { "key": "cla" },
                    "with": { "body": "format_template:text" },
                },
                {
                    "call": "set_check_run",
                    "params": { "name": "mintswarm/cla", "state": "$param.check" },
                    "with": { "pr": "$in.pr", "summary": "format_template:text" },
                },
            ],
        },
    }));
    let ActionImpl::Sequence { calls } = &post_cla_state.impl_ else {
        panic!("not a sequence: {post_cla_state:?}");
    };
    assert_eq!(calls.len(), 3);

    let merge_triage: Action = read(json!({
        "impl": { "kind": "agent", "agent": "merge_triager" },
        "inputs": { "issue": "issue", "delta": "pr_delta", "resolutions": "conflict_resolutions", "work_branch": "work_branch_delta" },
        "outputs": { "triage": "merge_triage" },
        "outcomes": ["clean", "investigate"],
    }));
    assert_eq!(
        merge_triage.outcomes,
        vec![
            Outcome::parse("clean").unwrap(),
            Outcome::parse("investigate").unwrap()
        ]
    );

    let implement_stage: Action = read(json!({
        "state": "implementing",
        "impl": { "kind": "sequence", "calls": [{ "call": "write_code" }] },
    }));
    assert_eq!(
        implement_stage.state.map(WorkState::state),
        Some(LifecycleState::Implementing)
    );
    let review_cap: Action = read(json!({
        "state": "escalated",
        "impl": { "kind": "human", "who": { "action": "approve_pr" }, "prompt": "Open findings: {$in.findings}" },
    }));
    assert_eq!(
        review_cap.state.map(WorkState::state),
        Some(LifecycleState::Escalated)
    );
}

#[test]
fn work_state_accepts_six_refuses_derived() {
    let action =
        |state: &str| json!({ "state": state, "impl": { "kind": "agent", "agent": "analyst" } });
    for state in [
        "planning",
        "awaiting approval",
        "implementing",
        "in review",
        "awaiting merge",
        "escalated",
    ] {
        let read: Action = read(action(state));
        assert_eq!(read.state.map(|s| s.state().as_str()), Some(state));
    }
    for state in ["none", "queued", "blocked", "done", "unknown"] {
        refused::<Action>(action(state));
        refused::<WorkState>(json!(state));
    }
    let schema = schemars::schema_for!(WorkState).to_value();
    assert_eq!(
        schema["enum"],
        json!([
            "planning",
            "awaiting approval",
            "implementing",
            "in review",
            "awaiting merge",
            "escalated"
        ])
    );
}

#[test]
fn an_agent_injects_distinct_providers() {
    let seeded: Agent = read(json!({ "inject": ["corpus_seed"] }));
    assert_eq!(seeded.inject, vec![name("corpus_seed")]);
    assert!(read::<Agent>(json!({})).inject.is_empty());
    refused::<Agent>(json!({ "inject": ["corpus_seed", "corpus_seed"] }));
}

#[test]
fn unknown_keys_refused() {
    refused::<Agent>(json!({ "model": "opus", "executor": "x" }));
    refused::<CustomKind>(json!({ "format": "markdown", "schema": {} }));
    refused::<Action>(json!({ "impl": { "kind": "agent", "agent": "a" }, "executor": "x" }));
    refused::<Action>(json!({ "impl": { "kind": "agent", "agent": "a", "extra": 1 } }));
    refused::<Action>(json!({
        "impl": { "kind": "command", "argv": ["true"], "exit_codes": {}, "extra": 1 },
    }));
    refused::<Action>(json!({
        "impl": { "kind": "human", "who": { "action": "x" }, "prompt": "p", "extra": 1 },
    }));
    refused::<Action>(json!({ "impl": { "kind": "sequence", "calls": [], "extra": 1 } }));
    refused::<Action>(json!({
        "impl": { "kind": "human", "who": { "action": "x", "extra": 1 }, "prompt": "p" },
    }));
    refused::<ParamDecl>(json!({ "type": "string", "extra": 1 }));
    refused::<ParamDecl>(json!({ "type": "action", "outputs": {}, "extra": 1 }));
}

#[test]
fn impl_kinds() {
    let block = |kind: Value| json!({ "impl": kind });
    let agent: Action = read(block(json!({ "kind": "agent", "agent": "analyst" })));
    assert!(matches!(agent.impl_, ActionImpl::Agent { ref fragments, .. } if fragments.is_empty()));
    let command: Action = read(block(
        json!({ "kind": "command", "argv": ["make"], "exit_codes": { "0": "pass" } }),
    ));
    assert!(matches!(command.impl_, ActionImpl::Command { .. }));
    let human: Action = read(block(
        json!({ "kind": "human", "who": { "action": "approve_plan" }, "prompt": "Approve?" }),
    ));
    assert!(matches!(human.impl_, ActionImpl::Human { .. }));
    let sequence: Action = read(block(json!({ "kind": "sequence", "calls": [] })));
    assert!(matches!(sequence.impl_, ActionImpl::Sequence { .. }));

    refused::<Action>(block(json!({ "kind": "builtin" })));
    refused::<Action>(block(json!({ "kind": "builtin", "agent": "analyst" })));
    refused::<Action>(block(json!({ "agent": "analyst" })));
    refused::<Action>(block(
        json!({ "kind": "command", "argv": [], "exit_codes": {} }),
    ));
    refused::<Action>(json!({}));
}

#[test]
fn default_is_never_an_outcome() {
    refused::<Outcome>(json!("default"));
    refused::<Action>(json!({
        "impl": { "kind": "agent", "agent": "a" },
        "outcomes": ["pass", "default"],
    }));
    refused::<Action>(json!({
        "impl": { "kind": "command", "argv": ["make"], "exit_codes": { "0": "default" } },
    }));
    let schema = schemars::schema_for!(Outcome).to_value();
    let excluded = schema["not"]["enum"].as_array().unwrap();
    assert!(excluded.contains(&json!("default")));
}

#[test]
fn kind_names_are_strings() {
    let action: Action = read(json!({
        "impl": { "kind": "agent", "agent": "a" },
        "inputs": {
            "custom": "my_custom_kind",
            "either": ["gate_report", "my_custom_kind"],
            "maybe": { "kind": "gate_report", "optional": true },
        },
        "outputs": {
            "report": "gate_report",
            "extra": { "kind": "my_custom_kind", "required_when": "fail" },
            "taken": { "kind": "gate_report", "from": "run_gates:report" },
        },
    }));
    let custom = &action.inputs[&name("custom")];
    assert!(matches!(&custom.kind, Kinds::One(kind) if kind.as_str() == "my_custom_kind"));
    assert_eq!(
        action.inputs[&name("either")],
        InputDecl {
            kind: Kinds::Any(vec![name("gate_report"), name("my_custom_kind")]),
            optional: false,
        }
    );
    assert!(action.inputs[&name("maybe")].optional);
    assert_eq!(action.outputs[&name("report")].kind.as_str(), "gate_report");
    let extra = &action.outputs[&name("extra")];
    assert_eq!(extra.kind.as_str(), "my_custom_kind");
    assert_eq!(extra.required_when, Some(name("fail")));
    assert_eq!(
        action.outputs[&name("taken")]
            .from
            .as_ref()
            .map(|r| r.to_string()),
        Some("run_gates:report".to_owned())
    );
}

#[test]
fn custom_kind_frontmatter_and_outcome() {
    let merge_triage: CustomKind = read(json!({
        "format": "markdown",
        "frontmatter": { "schema": "@mintswarm/pipeline/kinds/merge_triage.schema.json" },
        "outcome": "verdict",
        "template": "@mintswarm/pipeline/templates/merge_triage.md",
        "instructions": "@mintswarm/pipeline/fragments/merge-triage-output.md",
    }));
    assert!(matches!(
        merge_triage.frontmatter,
        Some(FrontmatterDecl::Schema(FileRef::Pack(_)))
    ));
    assert_eq!(merge_triage.outcome, Some(name("verdict")));
    assert!(matches!(merge_triage.template, Some(FileRef::Pack(_))));
    assert!(matches!(merge_triage.instructions, Some(FileRef::Pack(_))));

    let local: CustomKind =
        read(json!({ "frontmatter": { "schema": "pipelines/kinds/x.schema.json" } }));
    assert!(matches!(
        local.frontmatter,
        Some(FrontmatterDecl::Schema(FileRef::Local(_)))
    ));

    let plan: CustomKind = read(json!({ "frontmatter": { "builtin": "plan_data" } }));
    assert_eq!(
        plan.frontmatter,
        Some(FrontmatterDecl::Builtin(name("plan_data")))
    );
    assert_eq!(plan.outcome, None);

    let bare: CustomKind = read(json!({}));
    assert_eq!(bare.frontmatter, None);
    assert_eq!(bare.outcome, None);
}

#[test]
fn custom_kind_frontmatter_refused() {
    let kind = |frontmatter: Value| json!({ "frontmatter": frontmatter });
    refused::<CustomKind>(kind(json!({
        "builtin": "plan_data",
        "schema": "pipelines/kinds/x.schema.json",
    })));
    refused::<CustomKind>(kind(json!({ "path": "x" })));
    refused::<CustomKind>(kind(json!({})));
    refused::<CustomKind>(kind(json!("pipelines/kinds/x.schema.json")));
    refused::<CustomKind>(kind(json!({ "builtin": "Plan-Data" })));
    refused::<CustomKind>(json!({ "outcome": "verdict", "outcomes": ["clean"] }));
    refused::<CustomKind>(json!({ "outcome": "Verdict" }));
}

#[test]
fn action_evidence() {
    let agent = || json!({ "kind": "agent", "agent": "a" });
    let review: Action = read(json!({
        "impl": agent(),
        "outcomes": ["no_findings", "change_request"],
        "evidence": { "subject": "subject", "pass": ["no_findings"] },
    }));
    assert_eq!(
        review.evidence,
        Some(EvidenceDecl {
            subject: EvidenceSubject::Input(name("subject")),
            pass: vec![Outcome::parse("no_findings").unwrap()],
        })
    );

    let triage: Action = read(json!({
        "impl": agent(),
        "evidence": { "subject": { "provided": "pr_diff" }, "pass": ["clean"] },
    }));
    let Some(EvidenceDecl {
        subject: EvidenceSubject::Provider(provider),
        pass,
    }) = &triage.evidence
    else {
        panic!("not a provider subject: {triage:?}");
    };
    assert_eq!(provider.provided, name("pr_diff"));
    assert_eq!(provider.reference, None);
    assert_eq!(pass.len(), 1);

    let none: Action = read(json!({ "impl": agent() }));
    assert_eq!(none.evidence, None);

    let with = |evidence: Value| json!({ "impl": agent(), "evidence": evidence });
    refused::<Action>(with(json!({ "subject": "s", "pass": ["a"], "when": "x" })));
    refused::<Action>(with(json!({ "subject": "s" })));
    refused::<Action>(with(json!({ "pass": ["a"] })));
    refused::<Action>(with(json!({ "subject": "s", "pass": [] })));
    refused::<Action>(with(json!({ "subject": "s", "pass": ["default"] })));
    refused::<Action>(with(json!({ "subject": "S", "pass": ["a"] })));
    refused::<Action>(with(json!({ "subject": ["s"], "pass": ["a"] })));
    refused::<Action>(with(json!({
        "subject": { "provided": "pr_diff", "path": "x" },
        "pass": ["a"],
    })));
    refused::<Action>(with(json!({ "subject": {}, "pass": ["a"] })));
}

#[test]
fn kind_and_evidence_schemas() {
    let frontmatter = schemars::schema_for!(FrontmatterDecl).to_value();
    let branches = frontmatter["oneOf"].as_array().unwrap();
    assert_eq!(branches.len(), 2);
    for branch in branches {
        assert_eq!(branch["required"].as_array().unwrap().len(), 1);
        assert_eq!(branch["additionalProperties"], json!(false));
    }

    let subject = schemars::schema_for!(EvidenceSubject).to_value();
    assert_eq!(subject["oneOf"].as_array().unwrap().len(), 2);

    let evidence = schemars::schema_for!(EvidenceDecl).to_value();
    assert_eq!(evidence["additionalProperties"], json!(false));
    assert_eq!(evidence["properties"]["pass"]["minItems"], json!(1));
    assert_eq!(evidence["required"], json!(["subject", "pass"]));
}

#[test]
fn approves_is_a_key_of_the_human_form_only() {
    let human = |approves: Option<Value>| {
        let mut block =
            json!({ "kind": "human", "who": { "action": "approve_pr" }, "prompt": "p" });
        if let Some(approves) = approves {
            block["approves"] = approves;
        }
        json!({ "impl": block, "outcomes": ["approve", "change"] })
    };

    let approving: Action = read(human(Some(json!(["approve"]))));
    let ActionImpl::Human { approves, .. } = &approving.impl_ else {
        panic!("not a human action: {approving:?}");
    };
    assert_eq!(approves, &vec![Outcome::parse("approve").unwrap()]);
    let written = serde_json::to_value(&approving).unwrap();
    assert_eq!(written["impl"]["approves"], json!(["approve"]));
    assert_eq!(read::<Action>(written), approving);

    let absent: Action = read(human(None));
    let empty: Action = read(human(Some(json!([]))));
    assert_eq!(absent, empty);
    for action in [&absent, &empty] {
        let written = serde_json::to_value(action).unwrap();
        assert!(written["impl"].get("approves").is_none(), "{written}");
    }

    refused::<Action>(human(Some(json!(["default"]))));

    let forms = [
        json!({ "kind": "agent", "agent": "a" }),
        json!({ "kind": "command", "argv": ["make"], "exit_codes": { "0": "approve" } }),
        json!({ "kind": "sequence", "calls": [] }),
    ];
    for form in forms {
        read::<Action>(json!({ "impl": form.clone() }));
        let mut with = form;
        with["approves"] = json!(["approve"]);
        refused::<Action>(json!({ "impl": with }));
    }
}

#[test]
fn approves_schema() {
    let schema = schemars::schema_for!(ActionImpl).to_value();
    let branches = schema["oneOf"].as_array().unwrap();
    assert_eq!(branches.len(), 4);
    for branch in branches {
        let has = branch["properties"].get("approves").is_some();
        let human = branch["properties"]["kind"] == json!({ "type": "string", "const": "human" });
        assert_eq!(has, human, "{branch}");
        if human {
            let required = branch["required"].as_array().unwrap();
            assert!(!required.contains(&json!("approves")), "{branch}");
        }
    }
}
