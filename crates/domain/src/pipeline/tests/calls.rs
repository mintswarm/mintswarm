//! Call sites, chains, control expressions, `rounds`, timeouts and check keys, the malformed
//! forms at each action-level discriminated position, and the schemas.

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::pipeline::{
    Action, CallSite, Chain, ChainEntry, CheckConclusion, CheckName, CheckSpec, CustomKind,
    Duration, DurationUnit, FileRef, InputBinding, InputDecl, Name, Outcome, OutputDecl, ParamArg,
    Reset, RoundsEntry, StatusKey, TimeoutStep,
};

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
fn call_site_keys_deserialise() {
    let site: CallSite = read(json!({
        "call": "approve",
        "as": "approve_plan",
        "with": { "subject": "write_plan:plan", "issue": { "provided": "issue" } },
        "params": { "action": "approve_plan" },
        "outcome": { "change": [{ "restart": "write_plan" }], "reject": ["stop"], "approve": [] },
        "on_status": { "cannot_proceed": [{ "exit": "cannot_plan" }], "failed": ["escalate"] },
        "rounds": [{ "from": "review_plan", "max": 3, "exceeded": ["skip"] }],
        "timeouts": [{ "after": "2d", "then": ["escalate"] }],
        "before": [{ "call": "post_comment", "with": { "body": "$in.package" } }],
        "after": ["commit"],
    }));
    assert_eq!(site.call, name("approve"));
    assert_eq!(site.as_, Some(name("approve_plan")));
    assert_eq!(site.with.len(), 2);
    assert_eq!(site.params.len(), 1);
    assert_eq!(site.outcome.len(), 3);
    assert_eq!(site.on_status.len(), 2);
    assert_eq!(site.rounds.len(), 1);
    assert_eq!(site.timeouts.len(), 1);
    assert_eq!(site.timeout, None);
    assert_eq!(site.before.0.len(), 1);
    assert_eq!(
        site.after.0,
        vec![ChainEntry::Call(CallSite::bare(name("commit")))]
    );

    let run_gates: CallSite = read(json!({ "call": "run_gates", "timeout": "30m" }));
    assert_eq!(
        run_gates.timeout,
        Some(Duration {
            amount: 30,
            unit: DurationUnit::Minutes,
        })
    );

    let write_code: CallSite = read(json!({
        "call": "write_code",
        "rounds": [
            { "from": "run_gates", "max": 2, "exceeded": [{ "exit": "gates_exhausted" }] },
            {
                "from": "review_code",
                "max": 4,
                "exceeded": [{ "call": "review_cap", "with": { "findings": "review_code:findings" } }],
            },
        ],
    }));
    assert_eq!(write_code.rounds[0].max, 2);
    assert_eq!(write_code.rounds[1].from, name("review_code"));
    let review_code: CallSite = read(json!({
        "call": "review",
        "as": "review_code",
        "outcome": {
            "change_request": [
                { "reset": { "call": "write_code", "rounds": "run_gates" } },
                { "restart": "write_code" },
            ],
        },
    }));
    assert_eq!(
        review_code.outcome[&name("change_request")].0,
        vec![
            ChainEntry::Reset(Reset {
                call: name("write_code"),
                rounds: name("run_gates"),
            }),
            ChainEntry::Restart(name("write_code")),
        ]
    );

    let approve_plan: CallSite = read(json!({
        "call": "approve",
        "as": "approve_plan",
        "params": { "action": "approve_plan" },
        "timeouts": [
            { "after": "2d", "then": ["escalate"] },
            { "after": "5d", "then": [{ "call": "post_comment", "with": { "body": { "template": "Still waiting: {write_plan:plan}" } } }] },
        ],
    }));
    assert_eq!(approve_plan.timeouts.len(), 2);
    let ChainEntry::Call(post) = &approve_plan.timeouts[1].then.0[0] else {
        panic!("not a call: {approve_plan:?}");
    };
    assert!(matches!(
        post.with[&name("body")],
        InputBinding::Template(_)
    ));
}

fn review_check() -> Value {
    json!({
        "name": "mintswarm/review",
        "title": "@mintswarm/pipeline/templates/checks/review-title.md",
        "summary": "@mintswarm/pipeline/templates/checks/review-summary.md",
        "conclusions": { "no_findings": "success", "change_request": "failure", "default": "neutral" },
        "from": "write_code",
        "annotations": "findings",
    })
}

#[test]
fn check_key_deserialises() {
    let site: CallSite =
        read(json!({ "call": "review", "as": "review_code", "check": review_check() }));
    let check = site.check.expect("the site has a check");
    assert_eq!(check.name, CheckName::parse("mintswarm/review").unwrap());
    assert_eq!(check.name.as_str(), "mintswarm/review");
    assert_eq!(
        check.title,
        FileRef::parse("@mintswarm/pipeline/templates/checks/review-title.md").unwrap()
    );
    assert_eq!(
        check.summary,
        Some(FileRef::parse("@mintswarm/pipeline/templates/checks/review-summary.md").unwrap())
    );
    assert_eq!(check.conclusions.len(), 3);
    assert_eq!(
        check.conclusions[&name("no_findings")],
        CheckConclusion::Success
    );
    assert_eq!(
        check.conclusions[&name("change_request")],
        CheckConclusion::Failure
    );
    assert_eq!(
        check.conclusions[&name("default")],
        CheckConclusion::Neutral
    );
    assert_eq!(check.from, Some(name("write_code")));
    assert_eq!(check.annotations, Some(name("findings")));

    let minimal: CheckSpec = read(json!({
        "name": "mintswarm/landing",
        "title": "checks/landing-title.md",
        "conclusions": { "hit": "failure", "above_threshold": "success", "low": "action_required", "default": "in_progress" },
    }));
    assert_eq!(minimal.summary, None);
    assert_eq!(minimal.from, None);
    assert_eq!(minimal.annotations, None);
    assert_eq!(
        minimal.conclusions[&name("low")],
        CheckConclusion::ActionRequired
    );
    assert_eq!(
        minimal.conclusions[&name("default")],
        CheckConclusion::InProgress
    );
    let written = serde_json::to_value(&minimal).unwrap();
    for key in ["summary", "from", "annotations"] {
        assert!(written.get(key).is_none(), "{key} was written: {written}");
    }

    let bare: CallSite = read(json!({ "call": "run_gates" }));
    assert_eq!(bare.check, None);
    let written = serde_json::to_value(&bare).unwrap();
    assert!(
        written.get("check").is_none(),
        "check was written: {written}"
    );
}

#[test]
fn check_names_and_conclusions_refused() {
    for bad in [
        "review",
        "mintswarm/",
        "mintswarm/Review",
        "mintswarm/true",
        "other/review",
    ] {
        assert!(CheckName::parse(bad).is_err(), "{bad} was accepted");
        let mut check = review_check();
        check["name"] = json!(bad);
        refused::<CheckSpec>(check);
    }
    let mut check = review_check();
    check["conclusions"] = json!({ "no_findings": "skipped" });
    refused::<CheckSpec>(check);
    for key in ["name", "title", "conclusions"] {
        let mut check = review_check();
        check.as_object_mut().unwrap().remove(key);
        refused::<CheckSpec>(check);
    }
}

#[test]
fn unknown_keys_refused() {
    refused::<CallSite>(json!({
        "call": "assign",
        "params": { "reason": "escalation" },
        "before": ["commit"],
        "after": ["commit"],
        "extra": 1,
    }));
    refused::<RoundsEntry>(json!({ "from": "a", "max": 1, "exceeded": [], "extra": 1 }));
    refused::<TimeoutStep>(json!({ "after": "2d", "then": [], "extra": 1 }));
    refused::<Reset>(json!({ "call": "a", "rounds": "b", "extra": 1 }));
    refused::<Chain>(json!([{ "reset": { "call": "a", "rounds": "b", "extra": 1 } }]));
    let mut check = review_check();
    check["extra"] = json!(1);
    refused::<CheckSpec>(check.clone());
    refused::<CallSite>(json!({ "call": "review", "check": check }));
    refused::<Chain>(json!([{ "restart": "write_code", "check": review_check() }]));
}

#[test]
fn control_expressions_are_not_calls() {
    let chain: Chain = read(json!([
        "do_step",
        "skip",
        "stop",
        "rematch",
        { "restart": "write_plan" },
        { "skip_to": "publish" },
        { "exit": "cannot_plan" },
        { "reset": { "call": "write_code", "rounds": "run_gates" } },
        "escalate",
    ]));
    assert_eq!(
        chain.0,
        vec![
            ChainEntry::DoStep,
            ChainEntry::Skip,
            ChainEntry::Stop,
            ChainEntry::Rematch,
            ChainEntry::Restart(name("write_plan")),
            ChainEntry::SkipTo(name("publish")),
            ChainEntry::Exit(Outcome::parse("cannot_plan").unwrap()),
            ChainEntry::Reset(Reset {
                call: name("write_code"),
                rounds: name("run_gates"),
            }),
            ChainEntry::Call(CallSite::bare(name("escalate"))),
        ]
    );
    for bare in ["restart", "skip_to", "exit", "reset", "default"] {
        refused::<ChainEntry>(json!(bare));
    }
    for keyed in ["do_step", "skip", "stop", "rematch"] {
        refused::<ChainEntry>(json!({ keyed: "x" }));
    }
}

#[test]
fn malformed_positions_refused() {
    // Call-list entry.
    let sequence = |calls: Value| json!({ "impl": { "kind": "sequence", "calls": calls } });
    refused::<Action>(sequence(json!(["write_code"])));
    refused::<Action>(sequence(
        json!([{ "parallel": [[{ "call": "a" }], [{ "call": "b" }]] }]),
    ));
    refused::<Action>(sequence(json!([{ "as": "x" }])));
    refused::<Action>(sequence(json!([{ "restart": "a" }])));
    refused::<CallSite>(json!(["write_code"]));

    // Chain entry.
    refused::<ChainEntry>(json!(3));
    refused::<ChainEntry>(json!({ "restart": "a", "call": "b" }));
    refused::<ChainEntry>(json!({ "restart": "a", "exit": "b" }));
    refused::<ChainEntry>(json!({ "restart": "a", "as": "b" }));
    refused::<ChainEntry>(json!({}));
    refused::<ChainEntry>(json!("Bad"));
    refused::<ChainEntry>(json!({ "parallel": [] }));
    refused::<ChainEntry>(json!({ "exit": "default" }));

    // A call site carrying both timeout forms.
    refused::<CallSite>(json!({
        "call": "approve",
        "timeouts": [{ "after": "2d", "then": ["escalate"] }],
        "timeout": "30m",
    }));

    // Input binding.
    refused::<InputBinding>(json!({ "ref": "a:b" }));
    refused::<InputBinding>(json!({ "ref": "a:b", "path": "x" }));
    refused::<InputBinding>(json!({ "provided": "x", "template": "y" }));
    refused::<InputBinding>(json!({ "provided": "x", "path": "y" }));
    refused::<InputBinding>(json!({}));
    refused::<InputBinding>(json!(3));
    refused::<InputBinding>(json!("$in."));
    refused::<InputBinding>(json!("plan"));
    refused::<InputBinding>(json!({ "template": "{oops" }));

    // Input declaration.
    refused::<InputDecl>(json!(3));
    refused::<InputDecl>(json!({ "optional": true }));
    refused::<InputDecl>(json!({ "kind": "plan", "required_when": "x" }));
    refused::<InputDecl>(json!([]));
    refused::<InputDecl>(json!({ "kind": [] }));

    // Output declaration.
    refused::<OutputDecl>(json!(["plan"]));
    refused::<OutputDecl>(json!({ "kind": "plan", "optional": true, "required_when": "fail" }));
    refused::<OutputDecl>(json!({ "kind": "plan", "from": "plan" }));

    // Call arguments.
    for value in [json!(3), json!({ "x": "y" })] {
        let site: CallSite = read(json!({ "call": "a", "params": { "n": value.clone() } }));
        assert_eq!(site.params.get(&name("n")), Some(&ParamArg::Other(value)));
    }
    refused::<CallSite>(json!({ "call": "a", "params": { "n": "$bogus" } }));
    refused::<CallSite>(json!({ "call": "a", "with": { "n": ["a:b"] } }));
    refused::<CallSite>(json!({ "call": "a", "with": { "n": true } }));
    refused::<ChainEntry>(json!({ "check_verdict": { "assessment": "assess_plan" } }));
    refused::<Action>(sequence(
        json!([{ "check_verdict": { "assessment": "assess_plan" } }]),
    ));
}

fn chain(_: &Chain) {}

#[test]
fn one_chain_type() {
    let entries = json!([
        { "call": "post_comment", "with": { "body": "$in.package" } },
        { "reset": { "call": "write_code", "rounds": "run_gates" } },
        { "restart": "write_code" },
    ]);
    let action: Action = read(json!({
        "impl": { "kind": "agent", "agent": "a" },
        "before": entries,
        "after": entries,
        "rewind": entries,
        "outcome": { "done": entries },
        "on_status": { "failed": entries },
    }));
    let site: CallSite = read(json!({
        "call": "write_code",
        "rounds": [{ "from": "review_code", "max": 4, "exceeded": entries }],
        "timeouts": [{ "after": "1d", "then": entries }],
    }));
    let positions = [
        &action.before,
        &action.after,
        &action.rewind,
        &action.outcome[&name("done")],
        &action.on_status[&StatusKey::Failed],
        &site.rounds[0].exceeded,
        &site.timeouts[0].then,
    ];
    for position in positions {
        chain(position);
        assert_eq!(position, &action.before);
        assert_eq!(position.0.len(), 3);
    }
}

#[test]
fn schemas_generate() {
    let action = schemars::schema_for!(Action).to_value();
    assert_eq!(action["additionalProperties"], json!(false));
    let call_site = schemars::schema_for!(CallSite).to_value();
    assert_eq!(call_site["required"], json!(["call"]));
    let agent = schemars::schema_for!(crate::pipeline::Agent).to_value();
    assert_eq!(agent["additionalProperties"], json!(false));
    let kind = schemars::schema_for!(CustomKind).to_value();
    assert_eq!(kind["additionalProperties"], json!(false));
    let check = schemars::schema_for!(CheckSpec).to_value();
    assert_eq!(check["additionalProperties"], json!(false));
    assert_eq!(check["required"], json!(["name", "title", "conclusions"]));

    let entry = schemars::schema_for!(ChainEntry).to_value();
    let branches = entry["oneOf"].as_array().unwrap();
    assert_eq!(branches.len(), 7);
    assert_eq!(
        branches[0]["enum"],
        json!(["do_step", "skip", "stop", "rematch"])
    );
    let excluded = branches[1]["not"]["enum"].as_array().unwrap();
    for word in [
        "true", "false", "null", "do_step", "skip", "skip_to", "restart", "exit", "stop",
        "rematch", "reset", "default",
    ] {
        assert!(excluded.contains(&json!(word)), "{word} is not excluded");
    }
    assert!(!excluded.contains(&json!("write_plan")));

    let binding = schemars::schema_for!(InputBinding).to_value();
    assert_eq!(binding["oneOf"].as_array().unwrap().len(), 5);
}
