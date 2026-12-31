//! The pipeline loader's phase 4: bindings against declared kinds and `any<X>`, providers, calls
//! against the built-in signatures, `check_verdict`'s assessment, `type: action` outputs, outcome
//! keys, `who` against the context's tracker action names, cross-run refs against their candidate
//! origins, `origin_run` refused where there is no opening run, cut calls checked against their
//! definition, and findings folded into one error per declaration and offending value that lists
//! every call path, and every agent's `inject` against the providers.

#![cfg(test)]

use std::collections::BTreeSet;

use mintswarm_domain::pipeline::load::{
    DocumentSet, Driver, Ir, LoadContext, LoadError, LoadFailure, LoadInput, Origin, PackInput,
    Phase, SourceFile,
};
use mintswarm_domain::pipeline::{CallPath, PackWord};
use serde_json::{Value, json};

const FILE: &str = "pipelines/a.yaml";

/// The context every load here uses unless a test says otherwise.
fn context() -> LoadContext {
    LoadContext::default().with_tracker_actions(["approve_pr", "merge"])
}

/// A one-document project, [`FILE`], with the agent `g`, the custom kinds `kinds`, `actions` and
/// `pipelines`.
fn definitions(kinds: Value, actions: Value, pipelines: Value) -> DocumentSet {
    let document = json!({
        "version": 1,
        "agents": { "g": {} },
        "artefacts": kinds,
        "actions": actions,
        "pipelines": pipelines,
    });
    DocumentSet {
        documents: vec![(FILE.to_owned(), document)],
        listing: [(FILE.to_owned(), "0".repeat(64))].into(),
        contents: Default::default(),
    }
}

/// The plain custom kinds `plan`, `design` and `analysis`.
fn plain_kinds() -> Value {
    json!({ "plan": {}, "design": {}, "analysis": {} })
}

/// Loads through phase 4, so that no later phase judges these documents.
fn run(
    project: DocumentSet,
    packs: Vec<PackInput>,
    context: &LoadContext,
) -> Result<Ir, LoadFailure> {
    Driver::through(Phase::TYPECHECK).run(LoadInput { project, packs }, context)
}

/// Loads `kinds`, `actions` and `pipelines`, which must succeed.
fn loads(kinds: Value, actions: Value, pipelines: Value) -> Ir {
    run(definitions(kinds, actions, pipelines), vec![], &context())
        .unwrap_or_else(|failure| panic!("{failure}"))
}

/// The errors of a load of `kinds`, `actions` and `pipelines`, which must stop in phase 4.
fn phase_4_errors(kinds: Value, actions: Value, pipelines: Value) -> Vec<LoadError> {
    phase_4(run(
        definitions(kinds, actions, pipelines),
        vec![],
        &context(),
    ))
}

fn phase_4(result: Result<Ir, LoadFailure>) -> Vec<LoadError> {
    let failure = result.expect_err("the load fails");
    assert_eq!(failure.phase, Phase::TYPECHECK, "{failure}");
    failure.errors
}

/// Each error as `(code, entry name, call path)`; two errors with one summary fail the test.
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

fn trigger() -> Value {
    json!({ "issue": { "type": "Task" } })
}

/// A pipeline triggered by a Task, running `calls`.
fn pipeline(calls: Value) -> Value {
    json!({ "trigger": trigger(), "calls": calls })
}

fn sequence(calls: Value) -> Value {
    json!({ "impl": { "kind": "sequence", "calls": calls } })
}

/// An agent action running `g`, with `inputs` and `outputs`.
fn agent(inputs: Value, outputs: Value) -> Value {
    json!({ "impl": { "kind": "agent", "agent": "g" }, "inputs": inputs, "outputs": outputs })
}

/// A human action asking `who`.
fn human(who: &str) -> Value {
    json!({ "impl": { "kind": "human", "who": { "action": who }, "prompt": "Look" } })
}

#[test]
fn a_binding_of_another_kind_fails_phase_4_naming_the_call_path_and_both_kinds() {
    let actions = json!({
        "make": agent(json!({}), json!({ "d": "design" })),
        "use": agent(json!({ "x": "plan" }), json!({})),
        "s": sequence(json!([{ "call": "make" }, { "call": "use", "with": { "x": "make:d" } }])),
    });
    let pipelines = json!({ "p": pipeline(json!([{ "call": "s" }])) });
    let errors = phase_4_errors(plain_kinds(), actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[("kind_mismatch", "action s", "p/s/use")])
    );
    let message = &errors[0].message;
    assert!(
        message.contains("plan") && message.contains("design"),
        "{message}"
    );
}

#[test]
fn an_any_plan_data_input_accepts_only_kinds_whose_frontmatter_is_plan_data() {
    let kinds = json!({
        "plan": { "frontmatter": { "builtin": "plan_data" } },
        "bare": {},
        "analysis": { "frontmatter": { "builtin": "analysis_data" } },
    });
    let with_kind = |kind: &str| {
        let actions = json!({ "write": agent(json!({}), json!({ "out": kind })) });
        let pipelines = json!({
            "p": pipeline(json!([
                { "call": "write" },
                { "call": "plan_floor", "with": { "plan": "write:out" } },
            ])),
        });
        (actions, pipelines)
    };
    let (actions, pipelines) = with_kind("plan");
    loads(kinds.clone(), actions, pipelines);
    for refused in ["bare", "analysis"] {
        let (actions, pipelines) = with_kind(refused);
        let errors = phase_4_errors(kinds.clone(), actions, pipelines);
        assert_eq!(
            summary(&errors),
            expected(&[("kind_mismatch", "pipeline p", "p/plan_floor")]),
            "{refused}"
        );
    }
}

#[test]
fn an_unknown_provider_outcome_key_or_missing_built_in_input_fails_phase_4_at_its_call_path() {
    let mut picky = agent(json!({ "i": "plan" }), json!({}));
    picky["outcomes"] = json!(["ok"]);
    let actions = json!({ "w": agent(json!({ "i": "plan" }), json!({})), "picky": picky });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "w", "with": { "i": { "provided": "nonesuch" } } },
            {
                "call": "picky",
                "with": { "i": { "provided": "issue" } },
                "outcome": { "nope": ["stop"], "ok": [], "default": [] },
            },
            { "call": "plan_floor" },
        ])),
    });
    let errors = phase_4_errors(plain_kinds(), actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[
            ("unknown_provider", "pipeline p", "p/w"),
            ("kind_mismatch", "pipeline p", "p/picky"),
            ("unknown_outcome", "pipeline p", "p/picky"),
            ("missing_input", "pipeline p", "p/plan_floor"),
        ])
    );
}

#[test]
fn a_who_outside_the_context_names_fails_phase_4() {
    let with_who = |who: &str| {
        let actions = json!({ "ask": human(who) });
        let pipelines = json!({ "p": pipeline(json!([{ "call": "ask" }])) });
        run(
            definitions(json!({}), actions, pipelines),
            vec![],
            &context(),
        )
    };
    let errors = phase_4(with_who("approve_release"));
    assert_eq!(
        summary(&errors),
        expected(&[("unknown_tracker_action", "pipeline p", "p/ask")])
    );
    with_who("approve_pr").unwrap_or_else(|failure| panic!("{failure}"));
}

#[test]
fn an_inject_name_that_is_no_provider_fails_phase_4_on_the_agent() {
    let with_inject = |inject: Value| {
        let actions = json!({ "w": agent(json!({}), json!({})) });
        let pipelines = json!({ "p": pipeline(json!([{ "call": "w" }])) });
        let mut project = definitions(json!({}), actions, pipelines);
        project.documents[0].1["agents"]["g"]["inject"] = inject;
        run(project, vec![], &context())
    };
    let errors = phase_4(with_inject(json!(["nonesuch"])));
    assert_eq!(
        summary(&errors),
        expected(&[("unknown_provider", "agent g", "")])
    );
    with_inject(json!(["corpus_seed"])).unwrap_or_else(|failure| panic!("{failure}"));
}

/// A pack `@acme/base` at 1.0.0 with one document, `definitions.yaml`.
fn pack(document: Value) -> PackInput {
    PackInput {
        owner: PackWord::parse("acme").unwrap(),
        manifest: json!({
            "name": "base", "version": "1.0.0", "format": 1, "documents": ["definitions.yaml"],
        }),
        documents: vec![("definitions.yaml".to_owned(), document)],
        listing: ["pack.yaml", "definitions.yaml"]
            .map(|path| (path.to_owned(), "0".repeat(64)))
            .into(),
        contents: Default::default(),
    }
}

fn pack_file() -> SourceFile {
    SourceFile {
        origin: Origin::Pack {
            name: mintswarm_domain::pipeline::PackName::parse("@acme/base").unwrap(),
            version: mintswarm_domain::pipeline::SemVer::parse("1.0.0").unwrap(),
        },
        path: "definitions.yaml".to_owned(),
    }
}

#[test]
fn an_override_changing_an_input_kind_lists_every_calling_path() {
    let base = json!({
        "version": 1,
        "agents": { "g": {} },
        "artefacts": plain_kinds(),
        "actions": {
            "a": agent(json!({ "x": "plan" }), json!({})),
            "make_plan": agent(json!({}), json!({ "out": "plan" })),
            "make_analysis": agent(json!({}), json!({ "out": "analysis" })),
            "one": sequence(json!([
                { "call": "make_plan" },
                { "call": "a", "with": { "x": "make_plan:out" } },
            ])),
            "two": sequence(json!([
                { "call": "make_analysis" },
                { "call": "a", "with": { "x": "make_analysis:out" } },
            ])),
        },
    });
    let own = json!({
        "version": 1,
        "imports": [{ "pack": "@acme/base", "from": "https://example.com/packs", "tag": "base/v1.0.0" }],
        "actions": { "a": agent(json!({ "x": "design" }), json!({})) },
        "pipelines": { "p": pipeline(json!([{ "call": "one" }, { "call": "two" }])) },
    });
    let project = DocumentSet {
        documents: vec![(FILE.to_owned(), own)],
        listing: [(FILE.to_owned(), "0".repeat(64))].into(),
        contents: Default::default(),
    };
    let errors = phase_4(run(project, vec![pack(base)], &context()));
    assert_eq!(errors.len(), 1, "{errors:#?}");
    let error = &errors[0];
    assert_eq!(error.code.as_str(), "kind_mismatch");
    assert_eq!(error.call_path, path("p/one/a"));
    assert_eq!(error.related, vec![(pack_file(), path("p/two/a"))]);
    for part in ["p/one/a gives `plan`", "p/two/a gives `analysis`", "design"] {
        assert!(error.message.contains(part), "{part}: {}", error.message);
    }
}

#[test]
fn check_verdict_with_an_assessment_without_a_verdict_fails_phase_4() {
    let with_outputs = |outputs: Value| {
        let actions = json!({ "assess": agent(json!({}), outputs) });
        let pipelines = json!({
            "p": pipeline(json!([{ "call": "check_verdict", "params": { "assessment": "assess" } }])),
        });
        run(
            definitions(json!({}), actions, pipelines),
            vec![],
            &context(),
        )
    };
    let errors = phase_4(with_outputs(json!({ "report": "gate_report" })));
    assert_eq!(
        summary(&errors),
        expected(&[("action_outputs", "pipeline p", "p/check_verdict")])
    );
    with_outputs(json!({ "verdict": "verdict" })).unwrap_or_else(|failure| panic!("{failure}"));
}

#[test]
fn two_unknown_outcome_keys_at_one_call_site_give_two_errors() {
    let actions = json!({ "w": agent(json!({}), json!({})) });
    let pipelines = json!({
        "p": pipeline(json!([{ "call": "w", "outcome": { "one": [], "two": [] } }])),
    });
    let errors = phase_4_errors(json!({}), actions, pipelines);
    assert_eq!(errors.len(), 2, "{errors:#?}");
    assert!(errors.iter().all(|e| e.code.as_str() == "unknown_outcome"));
}

#[test]
fn a_called_action_with_a_wrong_literal_who_gives_one_error() {
    let actions = json!({ "ask": human("approve_release") });
    let pipelines = json!({
        "p": pipeline(json!([{ "call": "ask" }])),
        "q": pipeline(json!([{ "call": "ask" }])),
    });
    let errors = phase_4_errors(json!({}), actions, pipelines);
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_eq!(errors[0].call_path, path("p/ask"));
    assert_eq!(errors[0].related.len(), 1);

    let uncalled = phase_4_errors(
        json!({}),
        json!({ "ask": human("approve_release") }),
        json!({}),
    );
    assert_eq!(
        summary(&uncalled),
        expected(&[("unknown_tracker_action", "action ask", "")])
    );
}

#[test]
fn check_verdict_binds_its_flat_with_against_the_assessment_inputs() {
    let actions = json!({
        "assess": agent(
            json!({ "plan": "plan", "note": { "kind": "design", "optional": true } }),
            json!({ "verdict": "verdict" }),
        ),
        "make": agent(json!({}), json!({ "out": "analysis" })),
    });
    let call = |with: Value| json!({ "call": "check_verdict", "params": { "assessment": "assess" }, "with": with });
    let pipelines = json!({
        "left_out": pipeline(json!([call(json!({}))])),
        "unknown": pipeline(json!([
            { "call": "make" },
            call(json!({ "plan": "make:out", "extra": "make:out" })),
        ])),
    });
    let errors = phase_4_errors(plain_kinds(), actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[
            (
                "missing_input",
                "pipeline left_out",
                "left_out/check_verdict"
            ),
            ("unknown_input", "pipeline unknown", "unknown/check_verdict"),
            ("kind_mismatch", "pipeline unknown", "unknown/check_verdict"),
        ])
    );
}

#[test]
fn a_reference_nothing_defines_fails_as_unknown_reference() {
    let actions = json!({
        "make": agent(json!({}), json!({ "out": "plan" })),
        "use": agent(json!({ "x": "plan" }), json!({})),
        "s": sequence(json!([
            { "call": "make" },
            { "call": "use", "as": "no_call", "with": { "x": "nope:out" } },
            { "call": "use", "as": "no_output", "with": { "x": "make:other" } },
            { "call": "use", "as": "no_input", "with": { "x": "$in.missing" } },
        ])),
    });
    let pipelines = json!({ "p": pipeline(json!([{ "call": "s" }])) });
    let errors = phase_4_errors(plain_kinds(), actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[
            ("unknown_reference", "action s", "p/s/no_call"),
            ("unknown_reference", "action s", "p/s/no_output"),
            ("unknown_reference", "action s", "p/s/no_input"),
        ])
    );
}

#[test]
fn a_ref_on_a_plain_provider_or_none_on_a_run_provider_fails_as_provider_ref() {
    let actions = json!({ "use": agent(json!({ "x": "plan" }), json!({})) });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "use", "as": "on_issue", "with": { "x": { "provided": "issue", "ref": "a:b" } } },
            { "call": "use", "as": "on_origin", "with": { "x": { "provided": "origin_run" } } },
        ])),
    });
    let errors = phase_4_errors(plain_kinds(), actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[
            ("provider_ref", "pipeline p", "p/on_issue"),
            ("provider_ref", "pipeline p", "p/on_origin"),
        ])
    );
}

#[test]
fn a_kind_name_that_names_nothing_fails_as_unknown_kind() {
    let kinds = json!({ "odd": { "frontmatter": { "builtin": "plan" } }, "plan": {} });
    let actions = json!({ "w": agent(json!({ "i": "nonesuch" }), json!({})) });
    let errors = phase_4_errors(kinds, actions, json!({}));
    assert_eq!(
        summary(&errors),
        expected(&[
            ("unknown_kind", "kind odd", ""),
            ("unknown_kind", "action w", ""),
        ])
    );
}

#[test]
fn a_namespace_input_typed_any_fails_as_unknown_kind() {
    let actions = json!({ "w": agent(json!({ "j": "any" }), json!({})) });
    let errors = phase_4_errors(json!({}), actions, json!({}));
    assert_eq!(
        summary(&errors),
        expected(&[("unknown_kind", "action w", "")])
    );
}

#[test]
fn a_sequence_output_from_a_call_of_another_kind_fails_as_kind_mismatch() {
    let mut s = sequence(json!([{ "call": "make" }]));
    s["outputs"] = json!({ "res": { "kind": "plan", "from": "make:out" } });
    let actions = json!({ "make": agent(json!({}), json!({ "out": "design" })), "s": s });
    let pipelines = json!({ "p": pipeline(json!([{ "call": "s" }])) });
    let errors = phase_4_errors(plain_kinds(), actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[("kind_mismatch", "action s", "p/s")])
    );
}

#[test]
fn a_namespace_action_parameter_naming_an_action_without_its_outputs_fails() {
    let mut holder = sequence(json!([]));
    holder["params"] = json!({ "step": { "type": "action", "outputs": { "out": "plan" } } });
    let actions = json!({
        "holder": holder,
        "good": agent(json!({}), json!({ "out": "plan" })),
        "bad": agent(json!({}), json!({ "out": "design" })),
    });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "holder", "as": "fine", "params": { "step": "good" } },
            { "call": "holder", "as": "wrong", "params": { "step": "bad" } },
        ])),
    });
    let errors = phase_4_errors(plain_kinds(), actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[("action_outputs", "pipeline p", "p/wrong")])
    );
}

#[test]
fn a_cut_call_is_checked_against_its_definition() {
    let mut again = agent(json!({ "x": "plan" }), json!({ "out": "plan" }));
    again["after"] = json!([{ "call": "again", "with": { "x": { "provided": "issue" } } }]);
    let mut ask = human("$param.who");
    ask["params"] = json!({ "who": { "type": "string" } });
    ask["after"] = json!([{ "call": "ask", "params": { "who": "approve_release" } }]);
    let actions = json!({
        "make": agent(json!({}), json!({ "out": "plan" })),
        "again": again,
        "ask": ask,
    });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "make" },
            { "call": "again", "with": { "x": "make:out" } },
            { "call": "ask", "params": { "who": "approve_pr" } },
        ])),
    });
    let errors = phase_4_errors(plain_kinds(), actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[
            ("kind_mismatch", "action again", "p/again/again"),
            ("unknown_tracker_action", "action ask", "p/ask/ask"),
        ])
    );
}

#[test]
fn a_call_in_a_chain_of_a_nested_call_of_one_action_is_checked() {
    let actions = json!({ "w": agent(json!({}), json!({})) });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "w", "after": [{ "call": "w", "as": "retry", "after": ["merge"] }] },
        ])),
    });
    let errors = phase_4_errors(plain_kinds(), actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[("missing_input", "pipeline p", "p/w/retry/merge")])
    );
}

/// A Task pipeline `o` that reaches `open_draft_pr` through a hook, and a PR pipeline `q` whose
/// `use` binds `{ provided: origin_run, ref }`.
fn cross_run(reference: &str) -> Result<Ir, LoadFailure> {
    origin_run_under(
        json!({ "pr": { "head": "mintswarm/*", "events": ["checks_failed"] } }),
        reference,
    )
}

/// [`cross_run`]'s pipelines, `q` on `trigger`.
fn origin_run_under(trigger: Value, reference: &str) -> Result<Ir, LoadFailure> {
    let actions = json!({
        "make": agent(json!({}), json!({ "plan": "plan", "other": "design" })),
        "use": agent(json!({ "x": "plan" }), json!({})),
    });
    let pipelines = json!({
        "o": pipeline(json!([
            { "call": "make", "as": "s" },
            { "call": "push", "after": [{ "call": "open_draft_pr", "with": { "body": "s:plan" } }] },
        ])),
        "q": {
            "trigger": trigger,
            "calls": [{ "call": "use", "with": { "x": { "provided": "origin_run", "ref": reference } } }],
        },
    });
    run(
        definitions(plain_kinds(), actions, pipelines),
        vec![],
        &context(),
    )
}

#[test]
fn a_cross_run_ref_missing_or_mistyped_in_a_candidate_origin_fails_phase_4() {
    for reference in ["nope:plan", "s:other", "s:missing"] {
        let errors = phase_4(cross_run(reference));
        assert_eq!(
            summary(&errors),
            expected(&[("cross_run_ref", "pipeline q", "q/use")]),
            "{reference}"
        );
        assert!(
            errors[0].message.contains("`o`"),
            "{reference}: {}",
            errors[0].message
        );
    }
    cross_run("s:plan").unwrap_or_else(|failure| panic!("{failure}"));
}

#[test]
fn origin_run_needs_an_opening_run() {
    let openingless = [
        json!({ "pr": {
            "events": ["requested_action", "rerequested"],
            "check": "mintswarm/gates",
            "action": "rerun",
            "sender": [{ "action": "approve_pr" }],
        } }),
        json!({ "pr": { "events": ["synchronize"] } }),
        json!({ "comment": { "pr": { "state": "open" }, "kind": "any", "author": "any" } }),
    ];
    for trigger in openingless {
        let errors = phase_4(origin_run_under(trigger.clone(), "s:plan"));
        assert_eq!(
            summary(&errors),
            expected(&[("no_opening_run", "pipeline q", "q/use")]),
            "{trigger}"
        );
    }
    origin_run_under(json!({ "pr": { "events": ["checks_failed"] } }), "s:plan")
        .unwrap_or_else(|failure| panic!("{failure}"));
}

#[test]
fn a_cross_run_ref_with_no_candidate_origin_fails_phase_4() {
    let actions = json!({ "use": agent(json!({ "x": "plan" }), json!({})) });
    let pipelines = json!({
        "q": pipeline(json!([
            { "call": "use", "with": { "x": { "provided": "previous_run", "ref": "s:plan" } } },
        ])),
    });
    let errors = phase_4_errors(plain_kinds(), actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[("cross_run_ref", "pipeline q", "q/use")])
    );
    assert!(
        errors[0].message.contains("previous_run"),
        "{}",
        errors[0].message
    );
}

#[test]
fn a_sequence_reached_only_through_a_built_in_chain_is_checked_in_full() {
    let actions = json!({
        "make": agent(json!({}), json!({ "out": "design" })),
        "use": agent(json!({ "x": "plan" }), json!({})),
        "seq": sequence(json!([{ "call": "make" }, { "call": "use", "with": { "x": "make:out" } }])),
    });
    let pipelines = json!({
        "p": pipeline(json!([{
            "call": "push",
            "after": [{
                "call": "publish",
                "with": { "artefact": { "template": "Done" } },
                "outcome": { "default": [{ "call": "seq" }] },
            }],
        }])),
    });
    let errors = phase_4_errors(plain_kinds(), actions, pipelines);
    assert_eq!(
        summary(&errors),
        expected(&[("kind_mismatch", "action seq", "p/push/publish/seq/use")])
    );
}

#[test]
fn add_label_takes_a_label_or_a_component_exactly_once() {
    let calls = |params: Value| {
        json!({
            "p": pipeline(json!([{ "call": "add_label", "params": params }])),
        })
    };
    loads(
        json!({}),
        json!({}),
        calls(json!({ "component": "agents" })),
    );
    loads(json!({}), json!({}), calls(json!({ "label": "merged" })));
    let errors = phase_4_errors(json!({}), json!({}), calls(json!({})));
    assert_eq!(
        summary(&errors),
        expected(&[("missing_param", "pipeline p", "p/add_label")])
    );
    let errors = phase_4_errors(
        json!({}),
        json!({}),
        calls(json!({ "label": "merged", "component": "agents" })),
    );
    assert_eq!(
        summary(&errors),
        expected(&[("param_form", "pipeline p", "p/add_label")])
    );
}
