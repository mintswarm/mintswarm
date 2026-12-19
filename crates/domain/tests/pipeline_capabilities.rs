//! An agent's `capabilities`: how phase 1 reads the key and what it adds to the compiled
//! program, and the pipeline loader's phase 9 check against the context's ceiling, which names
//! every call path that uses an agent beyond it, those through an assessment included, and
//! reports a refused ceiling alone.

#![cfg(test)]

use std::collections::BTreeSet;

use mintswarm_domain::permissions::{Capability, Ceiling};
use mintswarm_domain::pipeline::load::{
    CompiledProgram, ContextCeiling, DocumentSet, LoadContext, LoadError, LoadErrorCode,
    LoadFailure, LoadInput, PackInput, Phase, SourceFile, compile, load,
};
use mintswarm_domain::pipeline::{Agent, PackWord};
use serde_json::{Value, json};

const FILE: &str = "pipelines/a.yaml";

/// A one-document project holding `agents`, `actions` and `pipelines`.
fn project(agents: Value, actions: Value, pipelines: Value) -> LoadInput {
    let document = json!({
        "version": 1,
        "agents": agents,
        "artefacts": { "plan": {} },
        "actions": actions,
        "pipelines": pipelines,
    });
    LoadInput {
        project: DocumentSet {
            documents: vec![(FILE.to_owned(), document)],
            listing: [(FILE.to_owned(), "0".repeat(64))].into(),
            contents: Default::default(),
        },
        packs: Vec::new(),
    }
}

/// An action that runs the agent `agent`.
fn run_by(agent: &str) -> Value {
    json!({ "impl": { "kind": "agent", "agent": agent } })
}

/// An action that runs the agent `agent` and gives a verdict.
fn judged_by(agent: &str) -> Value {
    json!({ "impl": { "kind": "agent", "agent": agent }, "outputs": { "verdict": "verdict" } })
}

/// A sequence assessment running `calls`, its verdict from its call `assess`.
fn assessment(calls: Value) -> Value {
    json!({
        "impl": { "kind": "sequence", "calls": calls },
        "outputs": { "verdict": { "kind": "verdict", "from": "assess:verdict" } },
    })
}

/// A `check_verdict` call of `assessment`, named `site`.
fn verdict(site: &str, assessment: &str) -> Value {
    json!({
        "call": "check_verdict",
        "as": site,
        "params": { "assessment": assessment, "mode": "judged", "threshold": 80 },
        "outcome": { "default": [] },
    })
}

/// A pipeline `p` running `calls`.
fn only(calls: Value) -> Value {
    json!({
        "p": {
            "trigger": { "issue": { "type": "Task" } },
            "state": "implementing",
            "calls": calls,
        },
    })
}

/// The context whose ceiling allows `capabilities` only.
fn allowing(capabilities: &[Capability]) -> LoadContext {
    let mut ceiling = Ceiling::open();
    ceiling.capabilities = capabilities.iter().copied().collect();
    LoadContext::default().with_ceiling(ContextCeiling::Read(ceiling))
}

/// A project whose one agent `g` is `agent`, called once.
fn one_agent(agent: Value) -> LoadInput {
    project(
        json!({ "g": agent }),
        json!({ "w": run_by("g") }),
        only(json!([{ "call": "w" }])),
    )
}

/// The errors of a load of `input` under `context`, which must stop in phase 9.
fn refused(input: LoadInput, context: &LoadContext) -> Vec<LoadError> {
    let failure: LoadFailure = load(input, context).expect_err("the load fails");
    assert_eq!(failure.phase, Phase::SECURITY, "{failure}");
    failure.errors
}

/// The one error of `errors`, a `capability_beyond_ceiling`.
fn the_one(errors: Vec<LoadError>) -> LoadError {
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_eq!(errors[0].code, LoadErrorCode::CapabilityBeyondCeiling);
    errors.into_iter().next().unwrap()
}

/// Every call path `error` names, its own first.
fn paths(error: &LoadError) -> Vec<String> {
    std::iter::once(&error.call_path)
        .chain(error.related.iter().map(|(_, path)| path))
        .map(ToString::to_string)
        .collect()
}

#[test]
fn a_list_parses_in_any_order_and_an_absent_key_is_none() {
    use Capability::{Edit, Search, Shell};

    for list in [
        json!(["edit", "search", "shell"]),
        json!(["shell", "edit", "search"]),
    ] {
        let agent: Agent = serde_json::from_value(json!({ "capabilities": list })).unwrap();
        assert_eq!(agent.capabilities, BTreeSet::from([Search, Shell, Edit]));
    }
    for absent in [json!({}), json!({ "capabilities": [] })] {
        let agent: Agent = serde_json::from_value(absent).unwrap();
        assert!(agent.capabilities.is_empty());
    }
}

#[test]
fn an_unknown_name_a_duplicate_and_a_null_stop_in_phase_1() {
    for list in [
        json!(["write"]),
        json!(["none"]),
        json!(["read", "read"]),
        Value::Null,
    ] {
        let input = one_agent(json!({ "capabilities": list }));
        let failure = load(input, &LoadContext::default()).expect_err("the load fails");
        assert_eq!(failure.phase, Phase::PARSE, "{list}: {failure}");
        assert_eq!(failure.errors.len(), 1, "{list}: {failure}");
        let error = &failure.errors[0];
        assert_eq!(error.code, LoadErrorCode::InvalidEntry, "{list}");
        assert_eq!(error.file, SourceFile::project(FILE), "{list}");
        assert_eq!(error.entry.as_ref().unwrap().to_string(), "agent g");
    }
}

#[test]
fn only_declared_capabilities_reach_the_program() {
    let program = |agent: Value| {
        compile(one_agent(agent), &LoadContext::default()).unwrap_or_else(|e| panic!("{e:#?}"))
    };
    let agent_of = |program: &CompiledProgram| -> Value {
        let bytes: Value = serde_json::from_slice(&program.canonical_bytes()).unwrap();
        bytes["agents"]["g"].clone()
    };
    let without = program(json!({}));
    let keys: Vec<String> = agent_of(&without)
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(
        keys.iter().map(String::as_str).collect::<BTreeSet<_>>(),
        BTreeSet::from(["effort", "fragments", "harness", "model"])
    );
    let empty = program(json!({ "capabilities": [] }));
    assert_eq!(empty.canonical_bytes(), without.canonical_bytes());

    let declaring = program(json!({ "capabilities": ["edit", "read"] }));
    assert_eq!(
        agent_of(&declaring)["capabilities"],
        json!(["read", "edit"])
    );
    assert_ne!(declaring.sha256(), without.sha256());
    let read = CompiledProgram::from_canonical_bytes(&declaring.canonical_bytes()).unwrap();
    assert_eq!(read, declaring);
}

#[test]
fn one_error_names_every_capability_beyond_the_ceiling() {
    let input = || one_agent(json!({ "capabilities": ["read", "shell", "edit"] }));
    let error = the_one(refused(input(), &allowing(&[Capability::Read])));
    assert_eq!(error.file, SourceFile::project(FILE));
    assert_eq!(error.entry.as_ref().unwrap().to_string(), "agent g");
    assert_eq!(paths(&error), ["p/w"]);
    assert!(error.message.contains("`shell`, `edit`"), "{error}");
    assert!(!error.message.contains("`read`"), "{error}");

    let wide = allowing(&[Capability::Read, Capability::Shell, Capability::Edit]);
    load(input(), &wide).unwrap_or_else(|failure| panic!("{failure}"));
    load(input(), &LoadContext::default()).unwrap_or_else(|failure| panic!("{failure}"));
    // An empty list allows nothing, and an agent that declares nothing is within it.
    the_one(refused(input(), &allowing(&[])));
    load(one_agent(json!({})), &allowing(&[])).unwrap_or_else(|failure| panic!("{failure}"));
}

/// Agents `g`, which declares `shell`, and `h`, which declares nothing.
fn two_agents() -> Value {
    json!({ "g": { "capabilities": ["shell"] }, "h": {} })
}

#[test]
fn one_error_names_every_call_path() {
    // `nested` runs the assessment its `judge` parameter names, so `outer` reaches `g` only
    // through a nested assessment given as `$param.judge`.
    let actions = json!({
        "w": run_by("g"),
        "other": run_by("h"),
        "s": { "impl": { "kind": "sequence", "calls": [{ "call": "w" }] } },
        "leaf": judged_by("g"),
        "assess": judged_by("h"),
        "listed": assessment(json!([{ "call": "w" }, { "call": "assess" }])),
        "nested": judged_by_param(),
        "outer": giving("nested", "leaf"),
    });
    let pipelines = only(json!([
        { "call": "w" },
        { "call": "s" },
        { "call": "other", "outcome": { "done": [{ "call": "w", "as": "chained" }] } },
        verdict("direct", "leaf"),
        verdict("sequence", "listed"),
        verdict("param", "outer"),
        verdict("unrelated", "assess"),
    ]));
    let input = || project(two_agents(), actions.clone(), pipelines.clone());
    let error = the_one(refused(input(), &allowing(&[Capability::Read])));
    let expected = [
        "p/w",
        "p/s/w",
        "p/other/chained",
        "p/direct",
        "p/sequence",
        "p/param",
    ];
    assert_eq!(paths(&error), expected);
    assert!(
        error
            .message
            .ends_with(&format!("at {}", expected.join(", "))),
        "{error}"
    );
    assert!(
        error
            .related
            .iter()
            .all(|(file, _)| *file == SourceFile::project(FILE)),
        "{error:#?}"
    );
    load(input(), &allowing(&[Capability::Shell])).unwrap_or_else(|failure| panic!("{failure}"));
}

/// The sequence whose `check_verdict`, `inner`, runs the assessment its parameter `judge` names.
fn judged_by_param() -> Value {
    json!({
        "impl": { "kind": "sequence", "calls": [verdict("inner", "$param.judge")] },
        "params": { "judge": { "type": "action", "outputs": { "verdict": "verdict" } } },
    })
}

/// A sequence assessment that calls `callee` with `judge`.
fn giving(callee: &str, judge: &str) -> Value {
    assessment(json!([
        { "call": callee, "params": { "judge": judge } },
        { "call": "assess" },
    ]))
}

/// The call paths named for `g` when `pipelines` runs `actions`, beside `leaf`, judged by `g`,
/// `assess`, judged by `h`, and `nested`, the sequence of [`judged_by_param`].
fn paths_to_g(mut actions: Value, calls: Value) -> Vec<String> {
    actions["leaf"] = judged_by("g");
    actions["assess"] = judged_by("h");
    actions["nested"] = judged_by_param();
    let input = project(two_agents(), actions, only(calls));
    paths(&the_one(refused(input, &allowing(&[]))))
}

#[test]
fn two_assessments_giving_one_sequence_different_judges_are_told_apart() {
    let actions = json!({
        "uses_g": giving("nested", "leaf"),
        "uses_h": giving("nested", "assess"),
    });
    let calls = json!([verdict("vg", "uses_g"), verdict("vh", "uses_h")]);
    assert_eq!(paths_to_g(actions, calls), ["p/vg"]);
}

#[test]
fn a_direct_calls_value_is_not_taken_for_an_assessments() {
    let calls = json!([
        { "call": "nested", "params": { "judge": "leaf" } },
        verdict("vh", "uses_h"),
    ]);
    let actions = json!({ "uses_h": giving("nested", "assess") });
    assert_eq!(paths_to_g(actions, calls), ["p/nested/inner"]);
}

#[test]
fn a_judge_passed_on_through_many_sequences_is_followed() {
    // `s0` to `s39` each call the next twice, passing the judge on as a string, so the definitions
    // hold 2^40 ways down to the `check_verdict` of `s40`.
    let passed_on = json!({ "judge": { "type": "string" } });
    let mut actions = json!({});
    for at in 0..40 {
        let next = format!("s{}", at + 1);
        let mut passing = judged_by_param();
        passing["params"] = passed_on.clone();
        passing["impl"]["calls"] = json!([
            { "call": next, "params": { "judge": "$param.judge" } },
            { "call": next, "as": "again", "params": { "judge": "$param.judge" } },
        ]);
        actions[format!("s{at}")] = passing;
    }
    actions["s40"] = judged_by_param();
    actions["s40"]["params"] = passed_on;
    actions["uses_g"] = giving("s0", "leaf");
    actions["uses_h"] = giving("s0", "assess");
    let calls = json!([verdict("vh", "uses_h"), verdict("vg", "uses_g")]);
    assert_eq!(paths_to_g(actions, calls), ["p/vg"]);
}

#[test]
fn an_agent_nothing_calls_fails_without_a_call_path() {
    let input = project(
        two_agents(),
        json!({ "other": run_by("h") }),
        only(json!([{ "call": "other" }])),
    );
    let error = the_one(refused(input, &allowing(&[])));
    assert_eq!(error.entry.as_ref().unwrap().to_string(), "agent g");
    assert!(error.call_path.0.is_empty(), "{error}");
    assert!(error.related.is_empty(), "{error}");
}

#[test]
fn each_agent_beyond_the_ceiling_has_an_error() {
    let input = project(
        json!({ "g": { "capabilities": ["shell"] }, "h": { "capabilities": ["edit"] } }),
        json!({ "w": run_by("g"), "other": run_by("h") }),
        only(json!([{ "call": "other" }, { "call": "w" }])),
    );
    let errors = refused(input, &allowing(&[Capability::Read]));
    let entries: Vec<String> = errors
        .iter()
        .map(|error| {
            format!(
                "{} {}",
                error.entry.as_ref().unwrap(),
                paths(error).join(",")
            )
        })
        .collect();
    assert_eq!(entries, ["agent g p/w", "agent h p/other"]);
}

#[test]
fn a_packs_agent_is_named_in_the_packs_file() {
    let pack = PackInput {
        owner: PackWord::parse("acme").unwrap(),
        manifest: json!({
            "name": "lib", "version": "1.0.0", "format": 1, "documents": ["definitions.yaml"],
        }),
        documents: vec![(
            "definitions.yaml".to_owned(),
            json!({
                "version": 1,
                "agents": { "g": { "capabilities": ["shell"] } },
                "actions": { "w": run_by("g") },
            }),
        )],
        listing: ["pack.yaml", "definitions.yaml"]
            .map(|path| (path.to_owned(), "0".repeat(64)))
            .into(),
        contents: Default::default(),
    };
    let mut input = project(json!({}), json!({}), only(json!([{ "call": "w" }])));
    input.project.documents[0].1["imports"] = json!([
        { "pack": "@acme/lib", "from": "https://example.com/packs", "tag": "lib/v1.0.0" },
    ]);
    input.packs.push(pack);
    let error = the_one(refused(input, &allowing(&[])));
    assert_eq!(error.file.to_string(), "@acme/lib@1.0.0/definitions.yaml");
    assert_eq!(error.entry.as_ref().unwrap().to_string(), "agent g");
    assert_eq!(paths(&error), ["p/w"]);
}

#[test]
fn a_refused_ceiling_is_the_only_error() {
    let context = LoadContext::default()
        .with_ceiling(ContextCeiling::Refused("unknown field `denies`".to_owned()));
    let errors = refused(one_agent(json!({ "capabilities": ["shell"] })), &context);
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_eq!(errors[0].code, LoadErrorCode::BadCeiling);
    assert_eq!(errors[0].file, SourceFile::project("ceiling.yaml"));
    assert!(errors[0].entry.is_none());
    assert!(
        errors[0].message.contains("unknown field `denies`"),
        "{}",
        errors[0]
    );
    assert_eq!(context.bad_ceiling().as_ref(), errors.first());
    assert_eq!(LoadContext::default().bad_ceiling(), None);
}
