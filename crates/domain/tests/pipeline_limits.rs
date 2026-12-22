//! The pipeline loader's limits: an entry nests at most 110 mappings and lists (phase 1); the
//! expansion holds at most 2,000 calls over one load, nested at most 24 deep (phase 3); one load
//! spends at most 10,000,000 units on what phases 2 to 10 copy and follow, the calls and restarts
//! open at once in phase 7 included; and each phase keeps findings up to 10,000,000 bytes of text.
//!
//! Every load here runs on a thread with a stack of 2 MB, set explicitly, the size of a spawned
//! thread's by default, so that a shape the limits miss overflows it rather than passing.

#![cfg(test)]

use std::sync::Arc;

use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::permissions::Ceiling;
use mintswarm_domain::pipeline::load::{
    CompiledProgram, ContextCeiling, DocumentSet, Driver, EntryCategory, EntryRef, Ir, LoadContext,
    LoadError, LoadErrorCode, LoadFailure, LoadInput, Phase, SourceFile,
};
use mintswarm_domain::pipeline::{CallPath, Name, Outcome};
use serde_json::{Map, Value, json};

const FILE: &str = "pipelines/a.yaml";

/// Runs `test` on a thread with a stack of 2 MB.
fn on_small_stack<T: Send + 'static>(test: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(test)
        .expect("the thread starts")
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// The definitions of one load: the document [`FILE`], with its agents, kinds, actions and
/// pipelines, and further files.
#[derive(Clone)]
struct Definitions {
    agents: Value,
    artefacts: Value,
    actions: Map<String, Value>,
    pipelines: Map<String, Value>,
    files: Vec<(String, Vec<u8>)>,
    documents: Vec<(String, Value)>,
}

impl Definitions {
    /// The agent `g`, the kinds `plan` and `notes`, and nothing else.
    fn new() -> Definitions {
        Definitions {
            agents: json!({ "g": {} }),
            artefacts: json!({ "plan": {}, "notes": {} }),
            actions: Map::new(),
            pipelines: Map::new(),
            files: Vec::new(),
            documents: Vec::new(),
        }
    }

    fn action(mut self, name: impl Into<String>, action: Value) -> Definitions {
        self.actions.insert(name.into(), action);
        self
    }

    fn pipeline(mut self, name: impl Into<String>, pipeline: Value) -> Definitions {
        self.pipelines.insert(name.into(), pipeline);
        self
    }

    fn file(mut self, path: impl Into<String>, bytes: Vec<u8>) -> Definitions {
        self.files.push((path.into(), bytes));
        self
    }

    fn input(self) -> LoadInput {
        let document = json!({
            "version": 1,
            "agents": self.agents,
            "artefacts": self.artefacts,
            "actions": self.actions,
            "pipelines": self.pipelines,
        });
        let mut documents = vec![(FILE.to_owned(), document)];
        documents.extend(self.documents);
        let mut listing: std::collections::BTreeMap<String, String> = documents
            .iter()
            .map(|(path, _)| (path.clone(), "0".repeat(64)))
            .collect();
        let mut contents = std::collections::BTreeMap::new();
        for (path, bytes) in self.files {
            listing.insert(path.clone(), sha256_hex(&bytes));
            contents.insert(path, bytes);
        }
        LoadInput {
            project: DocumentSet {
                documents,
                listing,
                contents,
            },
            packs: Vec::new(),
        }
    }
}

/// The context of every load here: the tracker action `approve_pr`, the setting `approval.x`,
/// and the open ceiling.
fn context() -> LoadContext {
    LoadContext::default()
        .with_tracker_actions(["approve_pr"])
        .with_settings(json!({ "approval": { "x": { "mode": "judged", "threshold": 80 } } }))
}

/// Loads `definitions` through `last`, under `context`, on a small stack.
fn run_with(
    definitions: Definitions,
    last: Phase,
    context: LoadContext,
) -> Result<Ir, LoadFailure> {
    on_small_stack(move || Driver::through(last).run(definitions.input(), &context))
}

/// Loads `definitions` through every phase on a small stack.
fn run(definitions: Definitions) -> Result<Ir, LoadFailure> {
    run_with(definitions, Phase::REPORT, context())
}

/// Loads `definitions`, which must succeed, and checks that its program reads back.
fn loads(definitions: Definitions) -> Ir {
    let ir = run(definitions).unwrap_or_else(|failure| panic!("the load passes: {failure}"));
    reads_back(&ir);
    ir
}

/// The program of `ir` reads back from its own bytes, on a small stack.
fn reads_back(ir: &Ir) {
    let bytes = CompiledProgram::from_ir(ir).canonical_bytes();
    on_small_stack(move || {
        CompiledProgram::from_canonical_bytes(&bytes)
            .unwrap_or_else(|error| panic!("the program reads back: {error}"));
    });
}

/// Where one error is expected: the phase, the code, the entry and the call path; the file is
/// [`FILE`].
struct At<'a> {
    phase: Phase,
    code: LoadErrorCode,
    entry: Option<(EntryCategory, &'a str)>,
    path: &'a str,
}

/// The one error of `result`, which must be the failure `at` describes.
fn refused(result: Result<Ir, LoadFailure>, at: At<'_>) -> LoadError {
    let failure = result.expect_err("the load fails");
    assert_eq!(failure.phase, at.phase, "{failure}");
    assert_eq!(failure.errors.len(), 1, "{failure}");
    let error = failure.errors[0].clone();
    assert_eq!(error.code, at.code, "{error}");
    assert_eq!(error.file, SourceFile::project(FILE), "{error}");
    let entry = at
        .entry
        .map(|(category, name)| EntryRef::new(category, name));
    assert_eq!(error.entry, entry, "{error}");
    assert_eq!(error.call_path.to_string(), at.path, "{error}");
    error
}

/// The one error of `result`, which must stop in `phase` with `code`; its place is returned for
/// the test to check.
fn refused_with(result: Result<Ir, LoadFailure>, phase: Phase, code: LoadErrorCode) -> LoadError {
    let failure = result.expect_err("the load fails");
    assert_eq!(failure.phase, phase, "{failure}");
    assert_eq!(failure.errors.len(), 1, "{failure}");
    let error = failure.errors[0].clone();
    assert_eq!(error.code, code, "{error}");
    error
}

/// A pipeline triggered by an issue of `type_`, in `implementing`, running `calls`.
fn pipeline_of(type_: &str, calls: Value) -> Value {
    json!({ "trigger": { "issue": { "type": type_ } }, "state": "implementing", "calls": calls })
}

/// A pipeline triggered by a Task, in `implementing`, running `calls`.
fn pipeline(calls: Value) -> Value {
    pipeline_of("Task", calls)
}

/// An agent action of `g` with `fields` beside its `impl`.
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

/// A human action asking `approve_pr`, with `outcomes`.
fn human(outcomes: &[&str]) -> Value {
    json!({
        "impl": { "kind": "human", "who": { "action": "approve_pr" }, "prompt": "Decide" },
        "outcomes": outcomes,
    })
}

/// `count` built-in `commit` calls, each in the `after` hook of the one before.
fn nested_commits(count: usize) -> Value {
    let mut call = json!({ "call": "commit" });
    for _ in 1..count {
        call = json!({ "call": "commit", "after": [call] });
    }
    call
}

/// A call path of `names`, joined by `/`.
fn path_of(names: &[&str]) -> String {
    names.join("/")
}

/// `name` repeated `count` times.
fn repeated(name: &str, count: usize) -> Vec<&str> {
    vec![name; count]
}

// Phase 1: nesting as written.

#[test]
fn an_unreached_action_is_held_to_the_entry_limit() {
    let at = |hooks: usize| {
        Definitions::new()
            .action("u", agent(json!({ "after": [nested_commits(hooks)] })))
            .action("w", agent(json!({})))
            .pipeline("p", pipeline(json!([{ "call": "w" }])))
    };
    loads(at(54));
    let error = refused(
        run(at(55)),
        At {
            phase: Phase::PARSE,
            code: LoadErrorCode::NestedTooDeep,
            entry: Some((EntryCategory::Action, "u")),
            path: &path_of(&[&["u"][..], &repeated("commit", 54)].concat()),
        },
    );
    assert!(error.message.contains("110"), "{error}");
}

// Phase 3: the issue's examples.

/// Actions `a0` to `a7`, each of the first seven calling the next six times in its `after`,
/// side by side, or each in the `after` of the one before when `nested`.
fn six_by_eight(nested: bool) -> Definitions {
    let mut definitions = Definitions::new().action("a7", agent(json!({})));
    for at in 0..7 {
        let next = format!("a{}", at + 1);
        let calls: Vec<Value> = (0..6)
            .map(|copy| json!({ "call": next, "as": format!("{next}_{copy}") }))
            .collect();
        let after = if nested {
            let mut call = json!({ "call": next });
            for _ in 1..6 {
                call = json!({ "call": next, "after": [call] });
            }
            vec![call]
        } else {
            calls
        };
        definitions = definitions.action(format!("a{at}"), agent(json!({ "after": after })));
    }
    definitions.pipeline("p", pipeline(json!([{ "call": "a0" }])))
}

#[test]
fn the_issue_s_examples_are_refused_once_at_a_call_path() {
    // The 2,001st call, in the depth-first order of the expansion.
    refused(
        run(six_by_eight(false)),
        At {
            phase: Phase::EXPAND,
            code: LoadErrorCode::TooManyCalls,
            entry: Some((EntryCategory::Action, "a6")),
            path: "p/a0/a1_0/a2_0/a3_1/a4_1/a5_4/a6_1/a7_0",
        },
    );
    // The 25th call below `p`: `a0`, then six of each of `a1` to `a3`, then six of `a4`.
    let nested = [
        &["p", "a0"][..],
        &repeated("a1", 6),
        &repeated("a2", 6),
        &repeated("a3", 6),
        &repeated("a4", 6),
    ]
    .concat();
    refused(
        run(six_by_eight(true)),
        At {
            phase: Phase::EXPAND,
            code: LoadErrorCode::NestedTooDeep,
            entry: Some((EntryCategory::Action, "a3")),
            path: &path_of(&nested),
        },
    );

    // Ten actions that each nest 30 calls of a leaf, the innermost calling the next.
    let mut definitions = Definitions::new()
        .action("l", agent(json!({})))
        .action("b9", agent(json!({})));
    for at in 0..9 {
        let mut call = json!({ "call": format!("b{}", at + 1) });
        for _ in 0..30 {
            call = json!({ "call": "l", "after": [call] });
        }
        definitions = definitions.action(format!("b{at}"), agent(json!({ "after": [call] })));
    }
    let definitions = definitions.pipeline("p", pipeline(json!([{ "call": "b0" }])));
    refused(
        run(definitions),
        At {
            phase: Phase::EXPAND,
            code: LoadErrorCode::NestedTooDeep,
            entry: Some((EntryCategory::Action, "b0")),
            path: &path_of(&[&["p", "b0"][..], &repeated("l", 24)].concat()),
        },
    );

    for count in [170, 800] {
        let definitions = Definitions::new()
            .action("u", agent(json!({ "after": [nested_commits(count)] })))
            .pipeline("p", pipeline(json!([{ "call": "u" }])));
        refused(
            run(definitions),
            At {
                phase: Phase::PARSE,
                code: LoadErrorCode::NestedTooDeep,
                entry: Some((EntryCategory::Action, "u")),
                path: &path_of(&[&["u"][..], &repeated("commit", 54)].concat()),
            },
        );
    }
}

// Phase 3: the number of calls.

/// `count` calls of `commit`, named `c0`, `c1` and so on from `from`.
fn commits(from: usize, count: usize) -> Value {
    Value::Array(
        (from..from + count)
            .map(|at| json!({ "call": "commit", "as": format!("c{at}") }))
            .collect(),
    )
}

#[test]
fn the_call_limit_counts_built_ins_over_all_pipelines() {
    loads(Definitions::new().pipeline("p", pipeline(commits(0, 2_000))));
    refused(
        run(Definitions::new().pipeline("p", pipeline(commits(0, 2_001)))),
        At {
            phase: Phase::EXPAND,
            code: LoadErrorCode::TooManyCalls,
            entry: Some((EntryCategory::Pipeline, "p")),
            path: "p/c2000",
        },
    );
    let split = |second: usize| {
        Definitions::new()
            .pipeline("p", pipeline_of("Task", commits(0, 1_000)))
            .pipeline("q", pipeline_of("Bug", commits(1_000, second)))
    };
    loads(split(1_000));
    refused(
        run(split(1_001)),
        At {
            phase: Phase::EXPAND,
            code: LoadErrorCode::TooManyCalls,
            entry: Some((EntryCategory::Pipeline, "q")),
            path: "q/c2000",
        },
    );
}

// Phase 3: the depth of calls.

/// The chains a call site holds that compile in every place.
const SHAPES: [&str; 5] = ["before", "after", "outcome", "on_status", "timeouts"];

/// `count` calls nested through the chain `shape`: each outer call is a `commit`, with its one
/// outcome, holding the next in that chain, the innermost a `post_comment` with one template
/// binding. An outer call with more outcomes would follow the calls below an `after` hook once
/// per outcome, and spend the budget before this depth.
fn nested_through(shape: &str, count: usize) -> Value {
    let mut call = json!({ "call": "post_comment", "with": { "body": { "template": "Hi" } } });
    for _ in 1..count {
        let mut outer = json!({ "call": "commit" });
        let chain = json!([call]);
        match shape {
            "before" => outer["before"] = chain,
            "after" => outer["after"] = chain,
            "outcome" => outer["outcome"] = json!({ "done": chain }),
            "on_status" => outer["on_status"] = json!({ "failed": chain }),
            "timeouts" => outer["timeouts"] = json!([{ "after": "1d", "then": chain }]),
            _ => unreachable!("{shape}"),
        }
        call = outer;
    }
    call
}

/// The places a chain of nested calls can stand in.
const PLACES: [&str; 4] = ["site", "action", "sequence", "limit"];

/// Definitions whose pipeline `p` reaches calls nested through `shape`, `depth` deep below `p`,
/// standing in `place`: the pipeline's call site, an action's own chain, a sequence's call list,
/// or the trigger's `limit.exceeded` chain.
fn nested_at(place: &str, shape: &str, depth: usize) -> Definitions {
    let definitions = Definitions::new()
        .action("h", human(&["yes", "no"]))
        .action("w", agent(json!({})));
    match place {
        "site" => definitions.pipeline("p", pipeline(json!([nested_through(shape, depth)]))),
        "action" => definitions
            .action(
                "u",
                agent(json!({ "after": [nested_through(shape, depth - 1)] })),
            )
            .pipeline("p", pipeline(json!([{ "call": "u" }]))),
        "sequence" => definitions
            .action(
                "s",
                sequence(json!([nested_through(shape, depth - 1)]), json!({})),
            )
            .pipeline("p", pipeline(json!([{ "call": "s" }]))),
        "limit" => {
            let mut p = pipeline(json!([{ "call": "w" }]));
            p["trigger"]["limit"] = json!({
                "per": "pr", "group": "g", "max": 1,
                "exceeded": [nested_through(shape, depth)],
            });
            definitions.pipeline("p", p)
        }
        _ => unreachable!("{place}"),
    }
}

#[test]
fn every_chain_shape_loads_and_reads_back_at_the_depth_limit() {
    for place in PLACES {
        for shape in SHAPES {
            let ir = run(nested_at(place, shape, 24))
                .unwrap_or_else(|failure| panic!("{place} {shape} at 24: {failure}"));
            reads_back(&ir);
            let error = refused_with(
                run(nested_at(place, shape, 25)),
                Phase::EXPAND,
                LoadErrorCode::NestedTooDeep,
            );
            assert_eq!(error.call_path.0.len(), 26, "{place} {shape}: {error}");
        }
    }
}

#[test]
fn sequences_called_from_sequences_stop_at_the_depth_limit() {
    let at = |depth: usize| {
        let mut definitions = Definitions::new().action(
            format!("s{}", depth - 1),
            sequence(json!([{ "call": "commit" }]), json!({})),
        );
        for level in 0..depth - 1 {
            let next = format!("s{}", level + 1);
            definitions = definitions.action(
                format!("s{level}"),
                sequence(json!([{ "call": next }]), json!({})),
            );
        }
        definitions.pipeline("p", pipeline(json!([{ "call": "s0" }])))
    };
    // `p/s0/…/s22/commit` is 24 deep; one more sequence makes it 25.
    loads(at(23));
    let mut path = vec!["p".to_owned()];
    path.extend((0..24).map(|level| format!("s{level}")));
    path.push("commit".to_owned());
    refused(
        run(at(24)),
        At {
            phase: Phase::EXPAND,
            code: LoadErrorCode::NestedTooDeep,
            entry: Some((EntryCategory::Action, "s23")),
            path: &path.join("/"),
        },
    );
}

#[test]
fn rounds_chains_stop_at_the_depth_limit() {
    // Each call holds the next in a `rounds` entry's `exceeded` chain.
    let nested = |count: usize| {
        let mut call = json!({ "call": "commit" });
        for _ in 1..count {
            call = json!({
                "call": "w",
                "rounds": [{ "from": "r", "max": 1, "exceeded": [call] }],
            });
        }
        call
    };
    let at = |count: usize| {
        Definitions::new().action("w", agent(json!({}))).pipeline(
            "p",
            pipeline(json!([{ "call": "w", "as": "r" }, nested(count)])),
        )
    };
    let through = |definitions: Definitions| run_with(definitions, Phase::EXPAND, context());
    through(at(24)).unwrap_or_else(|failure| panic!("24 deep: {failure}"));
    let error = refused_with(through(at(25)), Phase::EXPAND, LoadErrorCode::NestedTooDeep);
    assert_eq!(error.call_path.0.len(), 26, "{error}");
}

// Phase 2: what it keeps.

/// A name of `length` characters ending in `at`.
fn long_name(at: usize, length: usize) -> String {
    let tail = format!("_{at}");
    format!("{}{tail}", "n".repeat(length - tail.len()))
}

/// 48 `commit` hooks, each named with 92 characters, nested in one another's `after`, the
/// innermost holding `calls` in its own.
fn deep_hooks(calls: Vec<Value>) -> Value {
    let mut call = json!({ "call": "commit", "as": long_name(47, 92), "after": calls });
    for at in (0..47).rev() {
        call = json!({ "call": "commit", "as": long_name(at, 92), "after": [call] });
    }
    call
}

/// The error is at a call of [`deep_hooks`]: in the action `u`, below its 48 hooks, at `last`.
fn below_deep_hooks(error: &LoadError, last: &str) {
    let mut expected = vec!["u".to_owned()];
    expected.extend((0..48).map(|at| long_name(at, 92)));
    expected.push(last.to_owned());
    assert_eq!(
        error.call_path.to_string(),
        expected.join("/"),
        "{}",
        error.code
    );
    assert_eq!(error.entry, Some(EntryRef::new(EntryCategory::Action, "u")));
    assert_eq!(error.file, SourceFile::project(FILE));
}

/// An unreached action `u` whose `after` holds [`deep_hooks`] around `calls`, beside a
/// pipeline `p` calling `w`.
fn unreached(calls: Vec<Value>) -> Definitions {
    Definitions::new()
        .action("w", agent(json!({})))
        .action("u", agent(json!({ "after": [deep_hooks(calls)] })))
        .pipeline("p", pipeline(json!([{ "call": "w" }])))
}

/// A schema of the kind `note` holding `extra` beside its type.
fn schema(extra: Value) -> Vec<u8> {
    let mut schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
    });
    for (key, value) in extra.as_object().unwrap() {
        schema[key] = value.clone();
    }
    serde_json::to_vec(&schema).unwrap()
}

/// Definitions whose kinds `k0` to `k<count - 1>` share the schema file `schemas/s.json` with
/// `bytes`.
fn kinds_sharing(count: usize, bytes: Vec<u8>) -> Definitions {
    let mut definitions = Definitions::new()
        .action("w", agent(json!({})))
        .pipeline("p", pipeline(json!([{ "call": "w" }])))
        .file("schemas/s.json", bytes);
    let mut kinds = definitions.artefacts.as_object().unwrap().clone();
    for at in 0..count {
        kinds.insert(
            format!("k{at}"),
            json!({ "frontmatter": { "schema": "schemas/s.json" } }),
        );
    }
    definitions.artefacts = Value::Object(kinds);
    definitions
}

/// The error is at the kind `name`, in [`FILE`], with no call path.
fn at_kind(error: &LoadError, name: &str) {
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Kind, name)),
        "{error}"
    );
    assert_eq!(error.file, SourceFile::project(FILE), "{error}");
    assert!(error.call_path.0.is_empty(), "{error}");
}

/// A schema whose properties `p0`, `p1` and so on each hold one of `patterns`.
fn patterns(patterns: &[String]) -> Vec<u8> {
    let properties: Map<String, Value> = patterns
        .iter()
        .enumerate()
        .map(|(at, pattern)| {
            (
                format!("p{at}"),
                json!({ "type": "string", "pattern": pattern }),
            )
        })
        .collect();
    schema(json!({ "properties": properties }))
}

#[test]
fn what_phase_2_keeps_stops_at_the_budget() {
    // Resolved calls, each with its long path.
    let calls: Vec<Value> = (0..20_000)
        .map(|at| json!({ "call": "w", "as": format!("w{at}") }))
        .collect();
    let error = refused_with(
        run(unreached(calls)),
        Phase::RESOLVE,
        LoadErrorCode::ExpansionTooLarge,
    );
    below_deep_hooks(&error, "w2146");

    // Action-valued parameters, a record each.
    let mut holder = agent(json!({}));
    let params: Map<String, Value> = (0..1_000)
        .map(|at| (format!("q{at}"), json!({ "type": "action", "outputs": {} })))
        .collect();
    holder["params"] = Value::Object(params.clone());
    let given: Map<String, Value> = (0..1_000)
        .map(|at| (format!("q{at}"), json!("w")))
        .collect();
    let calls: Vec<Value> = (0..20)
        .map(|at| json!({ "call": "holder", "as": format!("h{at}"), "params": given }))
        .collect();
    let error = refused_with(
        run(unreached(calls).action("holder", holder)),
        Phase::RESOLVE,
        LoadErrorCode::ExpansionTooLarge,
    );
    below_deep_hooks(&error, "h2");

    // Kinds that share one large schema file.
    let big = schema(json!({ "description": "d".repeat(100_000) }));
    loads(kinds_sharing(5, big.clone()));
    let error = refused_with(
        run(kinds_sharing(20, big)),
        Phase::RESOLVE,
        LoadErrorCode::ExpansionTooLarge,
    );
    // The seventh kind in name order: `k0`, `k1`, `k10` to `k14`.
    at_kind(&error, "k14");

    // Patterns, paid for before the schema is checked or built.
    // Each would build an automaton far past the size limit, so the refusal comes first.
    let many: Vec<String> = (0..50)
        .map(|at| format!("x?b{{{}}}y", 200_000 + at))
        .collect();
    let error = refused_with(
        run(kinds_sharing(1, patterns(&many))),
        Phase::RESOLVE,
        LoadErrorCode::ExpansionTooLarge,
    );
    at_kind(&error, "k0");
    let few: Vec<String> = (0..10)
        .map(|at| format!("x?b{{{}}}y", 1_000 + at))
        .collect();
    loads(kinds_sharing(1, patterns(&few)));
    let lookaheads = format!("^{}b", "(?=a)".repeat(50));
    let error = refused_with(
        run(kinds_sharing(1, patterns(&[lookaheads]))),
        Phase::RESOLVE,
        LoadErrorCode::ExpansionTooLarge,
    );
    at_kind(&error, "k0");
}

// Phase 3: what the expansion copies.

#[test]
fn copied_definitions_stop_at_the_budget() {
    // A hook holding a long text, copied with each call.
    let texted = agent(json!({
        "after": [{ "call": "post_comment", "with": { "body": { "template": "t".repeat(20_000) } } }],
    }));
    let calls: Vec<Value> = (0..1_900)
        .map(|at| json!({ "call": "t", "as": format!("t{at}") }))
        .collect();
    let definitions = Definitions::new()
        .action("t", texted)
        .pipeline("p", pipeline(Value::Array(calls)));
    let error = refused_with(
        run(definitions),
        Phase::EXPAND,
        LoadErrorCode::ExpansionTooLarge,
    );
    assert_eq!(error.call_path.to_string(), "p/t481");
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Pipeline, "p"))
    );

    // A `rewind` chain of resets, copied with each call.
    let resets: Vec<Value> = (0..1_000)
        .map(|_| json!({ "reset": { "call": "r", "rounds": "r" } }))
        .collect();
    let rewound = agent(json!({ "rewind": resets }));
    let calls: Vec<Value> = (0..1_900)
        .map(|at| json!({ "call": "t", "as": format!("t{at}") }))
        .collect();
    let definitions = Definitions::new()
        .action("t", rewound)
        .pipeline("p", pipeline(Value::Array(calls)));
    let error = refused_with(
        run(definitions),
        Phase::EXPAND,
        LoadErrorCode::ExpansionTooLarge,
    );
    assert_eq!(error.call_path.to_string(), "p/t269");
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Pipeline, "p"))
    );

    // One value given to many placeholders.
    let prompt: String = (0..20_000).map(|_| "{$param.v}").collect();
    let prompted = json!({
        "impl": { "kind": "human", "who": { "action": "approve_pr" }, "prompt": prompt },
        "params": { "v": { "type": "string" } },
    });
    let definitions = Definitions::new().action("t", prompted).pipeline(
        "p",
        pipeline(json!([{ "call": "t", "params": { "v": "v".repeat(200_000) } }])),
    );
    let error = refused_with(
        run(definitions),
        Phase::EXPAND,
        LoadErrorCode::ExpansionTooLarge,
    );
    assert_eq!(error.call_path.to_string(), "p/t");
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Pipeline, "p"))
    );

    // Uses of a parameter in an unreached action, in one template below its hooks.
    let template: String = (0..200_000).map(|_| "{$param.v}").collect();
    let uses =
        vec![json!({ "call": "post_comment", "with": { "body": { "template": template } } })];
    let mut definitions = unreached(uses);
    definitions.actions["u"]["params"] = json!({ "v": { "type": "string" } });
    let error = refused_with(
        run(definitions),
        Phase::EXPAND,
        LoadErrorCode::ExpansionTooLarge,
    );
    assert_eq!(error.entry, Some(EntryRef::new(EntryCategory::Action, "u")));
    assert!(error.call_path.0.is_empty(), "{error}");
}

// Phase 4.

/// The assessment `j`, an agent action giving a verdict.
fn judge() -> Value {
    agent(json!({ "outputs": { "verdict": "verdict" } }))
}

#[test]
fn nested_verdict_calls_pay_for_their_call_sites() {
    let mut call = json!({
        "call": "check_verdict",
        "params": { "assessment": "j", "mode": "$setting.approval.x.mode" },
        "outcome": { "default": vec!["stop"; 15_000] },
    });
    for _ in 1..22 {
        call = json!({
            "call": "check_verdict",
            "params": { "assessment": "j", "mode": "$setting.approval.x.mode" },
            "after": [call],
        });
    }
    let calls: Vec<Value> = (0..40)
        .map(|at| json!({ "call": "v", "as": format!("v{at}") }))
        .collect();
    let definitions = Definitions::new()
        .action("j", judge())
        .action("v", agent(json!({ "after": [call] })))
        .pipeline("p", pipeline(Value::Array(calls)));
    let error = refused_with(
        run(definitions),
        Phase::TYPECHECK,
        LoadErrorCode::ExpansionTooLarge,
    );
    let mut path = vec!["p", "v2"];
    path.extend(repeated("check_verdict", 7));
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Action, "v")),
        "{error}"
    );
    assert_eq!(error.call_path.to_string(), path.join("/"), "{error}");
}

/// `origins` Task pipelines `o0`, `o1` and so on, each opening a draft PR from the plan of its
/// call `s`, and a PR pipeline `q` whose `readers` calls each bind `refs` inputs to `reference`
/// in the origin run.
fn cross_run_shape(origins: usize, readers: usize, refs: usize, reference: &str) -> Definitions {
    let inputs: Map<String, Value> = (0..refs)
        .map(|at| (format!("x{at}"), json!("plan")))
        .collect();
    let bound: Map<String, Value> = (0..refs)
        .map(|at| {
            (
                format!("x{at}"),
                json!({ "provided": "origin_run", "ref": reference }),
            )
        })
        .collect();
    let mut definitions = Definitions::new()
        .action("make", agent(json!({ "outputs": { "plan": "plan" } })))
        .action("use", agent(json!({ "inputs": inputs })));
    for at in 0..origins {
        definitions = definitions.pipeline(
            format!("o{at}"),
            pipeline_of(
                &format!("T{at}"),
                json!([
                    { "call": "make", "as": "s" },
                    { "call": "push", "after": [{ "call": "open_draft_pr", "with": { "body": "s:plan" } }] },
                ]),
            ),
        );
    }
    let calls: Vec<Value> = (0..readers)
        .map(|at| json!({ "call": "use", "as": format!("u{at}"), "with": bound }))
        .collect();
    definitions.pipeline(
        "q",
        json!({
            "trigger": { "pr": { "head": "mintswarm/*", "events": ["checks_failed"] } },
            "state": "implementing",
            "calls": calls,
        }),
    )
}

#[test]
fn cross_run_refs_by_candidates_stop_at_the_budget() {
    let error = refused_with(
        run(cross_run_shape(300, 100, 20, "s:plan")),
        Phase::TYPECHECK,
        LoadErrorCode::ExpansionTooLarge,
    );
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Pipeline, "q")),
        "{error}"
    );
    assert_eq!(error.call_path.to_string(), "q/u15", "{error}");
}

// Phase 5.

#[test]
fn copied_routes_stop_at_the_budget() {
    let outcomes: Vec<String> = (0..10_000).map(|at| format!("o{at}")).collect();
    let definitions = Definitions::new()
        .action("m", agent(json!({ "outcomes": outcomes })))
        .pipeline(
            "p",
            pipeline(json!([{ "call": "m", "outcome": { "default": vec!["stop"; 2_000] } }])),
        );
    let error = refused_with(
        run(definitions),
        Phase::ROUTING,
        LoadErrorCode::ExpansionTooLarge,
    );
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Pipeline, "p")),
        "{error}"
    );
    assert_eq!(error.call_path.to_string(), "p/m", "{error}");

    let outcomes: Vec<String> = (0..1_000).map(|at| format!("o{at}")).collect();
    let mut chain: Vec<Value> = (0..2_000)
        .map(|_| json!({ "reset": { "call": "r", "rounds": "m" } }))
        .collect();
    chain.push(json!({ "restart": "r" }));
    let definitions = Definitions::new()
        .action("w", agent(json!({})))
        .action("m", agent(json!({ "outcomes": outcomes })))
        .pipeline(
            "p",
            pipeline(json!([
                { "call": "w", "as": "r", "rounds": [{ "from": "m", "max": 1, "exceeded": ["skip"] }] },
                { "call": "m", "outcome": { "default": chain } },
            ])),
        );
    let error = refused_with(
        run(definitions),
        Phase::ROUTING,
        LoadErrorCode::ExpansionTooLarge,
    );
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Pipeline, "p")),
        "{error}"
    );
    assert_eq!(error.call_path.to_string(), "p/m", "{error}");

    let hooked = |calls: usize, hooks: usize| {
        let inner: Vec<Value> = (0..calls)
            .map(|at| json!({ "call": "commit", "as": format!("c{at}") }))
            .collect();
        let after: Vec<Value> = (0..hooks)
            .map(|at| json!({ "call": "commit", "as": format!("h{at}") }))
            .collect();
        Definitions::new()
            .action("s", sequence(Value::Array(inner), json!({})))
            .pipeline("p", pipeline(json!([{ "call": "s", "after": after }])))
    };
    let error = refused_with(
        run(hooked(900, 900)),
        Phase::ROUTING,
        LoadErrorCode::ExpansionTooLarge,
    );
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Action, "s")),
        "{error}"
    );
    assert_eq!(error.call_path.to_string(), "p/s/c175", "{error}");
    loads(hooked(300, 300));

    let inputs: Map<String, Value> = (0..1_000)
        .map(|at| {
            (
                format!("i{at}"),
                json!({ "kind": "issue", "optional": true }),
            )
        })
        .collect();
    let bound: Map<String, Value> = (0..1_000)
        .map(|at| (format!("i{at}"), json!({ "provided": "issue" })))
        .collect();
    let inner: Vec<Value> = (0..1_500)
        .map(|at| json!({ "call": "commit", "as": format!("c{at}") }))
        .collect();
    let definitions = Definitions::new()
        .action(
            "s",
            sequence(Value::Array(inner), json!({ "inputs": inputs })),
        )
        .pipeline("p", pipeline(json!([{ "call": "s", "with": bound }])));
    let error = refused_with(
        run(definitions),
        Phase::ROUTING,
        LoadErrorCode::ExpansionTooLarge,
    );
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Action, "s")),
        "{error}"
    );
    assert_eq!(error.call_path.to_string(), "p/s/c233", "{error}");
}

// Phase 6.

#[test]
fn kept_restarts_stop_at_the_budget() {
    let timeouts: Vec<Value> = (0..10_000)
        .map(|_| json!({ "after": "1d", "then": [{ "restart": "r" }] }))
        .collect();
    let asked = json!({ "call": "h", "timeouts": timeouts });
    let first = long_name(0, 92);
    let calls = json!([
        { "call": "w", "as": "r", "rounds": [{ "from": first, "max": 1, "exceeded": ["skip"] }] },
        deep_hooks(vec![asked]),
    ]);
    let definitions = Definitions::new()
        .action("w", agent(json!({})))
        .action("h", human(&["yes", "no"]))
        .action("u", sequence(calls, json!({})))
        .pipeline("p", pipeline(json!([{ "call": "w" }])));
    let error = refused_with(
        run(definitions),
        Phase::TERMINATION,
        LoadErrorCode::ExpansionTooLarge,
    );
    // The human call below the 48 hooks of the unreached sequence `u`.
    let mut path = vec!["u".to_owned()];
    path.extend((0..48).map(|at| long_name(at, 92)));
    path.push("h".to_owned());
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Action, "u")),
        "{error}"
    );
    assert_eq!(error.call_path.to_string(), path.join("/"), "{error}");
}

/// 500 actions in a chain, each passing its parameter `step` on to the next, and an unreached
/// action `z` giving 20 names of 10 characters to the first. With `rising`, each action's name
/// sorts after the one it calls, so each pass over the actions carries the names one further.
fn names_passed_on(rising: bool) -> Definitions {
    let name = |at: usize| {
        if rising {
            format!("c{:03}", 499 - at)
        } else {
            format!("c{at:03}")
        }
    };
    let mut definitions = Definitions::new().action("w", agent(json!({})));
    for at in 0..500 {
        let mut action = if at == 499 {
            agent(json!({}))
        } else {
            agent(json!({
                "after": [{ "call": name(at + 1), "params": { "step": "$param.step" } }],
            }))
        };
        action["params"] = json!({ "step": { "type": "string" } });
        definitions = definitions.action(name(at), action);
    }
    let calls: Vec<Value> = (0..20)
        .map(|at| json!({ "call": name(0), "as": format!("z{at}"), "params": { "step": format!("n{at:09}") } }))
        .collect();
    definitions
        .action("z", agent(json!({ "after": calls })))
        .pipeline("p", pipeline(json!([{ "call": "w" }])))
}

#[test]
fn names_passed_on_stop_at_the_budget() {
    let error = refused_with(
        run(names_passed_on(true)),
        Phase::TERMINATION,
        LoadErrorCode::ExpansionTooLarge,
    );
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Action, "c442")),
        "{error}"
    );
    assert_eq!(error.call_path.to_string(), "", "{error}");
    loads(names_passed_on(false));
}

// Phase 7.

/// An agent action with the outcomes `o0` to `o<count - 1>`.
fn with_outcomes(count: usize) -> Value {
    let outcomes: Vec<String> = (0..count).map(|at| format!("o{at}")).collect();
    agent(json!({ "outcomes": outcomes }))
}

/// `depth` calls of `m`, each in the `default` chain of the one before, the innermost `inner`.
fn nested_defaults(depth: usize, inner: Value) -> Value {
    let mut call = inner;
    for _ in 0..depth {
        call = json!({ "call": "m", "outcome": { "default": [call] } });
    }
    call
}

#[test]
fn nested_default_chains_stop_at_the_budget() {
    let definitions = Definitions::new().action("m", with_outcomes(3)).pipeline(
        "p",
        pipeline(json!([nested_defaults(23, json!({ "call": "m" }))])),
    );
    let error = refused_with(
        run(definitions),
        Phase::ASSIGNMENT,
        LoadErrorCode::ExpansionTooLarge,
    );
    // The innermost of the 24 calls is where the budget ends.
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Pipeline, "p")),
        "{error}"
    );
    assert_eq!(
        error.call_path.to_string(),
        path_of(&[&["p"][..], &repeated("m", 24)].concat()),
        "{error}"
    );
}

/// Guards `t0` to `t<count - 1>` and a last call `z` of `m` whose `default` restarts `t0`; the
/// `exceeded` chain of each guard, from `z`, restarts the next guard, through each outcome of a
/// call of `m` when `through` is set.
fn guards(count: usize, through: bool) -> Definitions {
    let mut calls: Vec<Value> = (0..count)
        .map(|at| {
            let next = json!({ "restart": format!("t{}", at + 1) });
            let exceeded = if at + 1 == count {
                json!(["skip"])
            } else if through {
                json!([{ "call": "m", "outcome": { "default": [next] } }])
            } else {
                json!([next])
            };
            json!({
                "call": "w",
                "as": format!("t{at}"),
                "rounds": [{ "from": "z", "max": 1, "exceeded": exceeded }],
            })
        })
        .collect();
    calls.push(json!({ "call": "m", "as": "z", "outcome": { "default": [{ "restart": "t0" }] } }));
    Definitions::new()
        .action("w", agent(json!({})))
        .action("m", with_outcomes(3))
        .pipeline("p", pipeline(Value::Array(calls)))
}

#[test]
fn guards_that_restart_one_another_stop() {
    let error = refused_with(
        run(guards(11, true)),
        Phase::ASSIGNMENT,
        LoadErrorCode::ExpansionTooLarge,
    );
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Pipeline, "p")),
        "{error}"
    );
    assert_eq!(error.call_path.to_string(), "p/t9/m", "{error}");
    let error = refused_with(
        run(guards(1_900, false)),
        Phase::ASSIGNMENT,
        LoadErrorCode::NestedTooDeep,
    );
    // The call of `z` and the restarts it leads to open one level each; the restart that would
    // open a 25th is refused, at the `exceeded` chain that holds it.
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Pipeline, "p")),
        "{error}"
    );
    assert_eq!(error.call_path.to_string(), "p/t22", "{error}");
}

/// An origin pipeline `o` that writes a plan in `mk`, then calls the sequence `s0`; the
/// sequences `s0` to `s<levels - 1>` each call the next in the `default` chain of `m`, with 10
/// outcomes, so that each frame reaches the next from 10 points, and the last opens a draft PR.
/// A reader `q` binds the plan of `mk` in the origin run.
fn repeated_sequences(levels: usize, optional: bool) -> Definitions {
    let plan = if optional {
        json!({ "kind": "plan", "optional": true })
    } else {
        json!("plan")
    };
    let mut definitions = Definitions::new()
        .action("m", with_outcomes(10))
        .action("mk", agent(json!({ "outputs": { "plan": plan } })))
        .action("use", agent(json!({ "inputs": { "plan": "plan" } })));
    let draft = json!({ "call": "open_draft_pr", "with": { "body": { "template": "Draft" } } });
    for level in 0..levels {
        let calls = if level + 1 == levels {
            json!([{ "call": "push", "after": [draft] }])
        } else {
            json!([{ "call": "m", "outcome": { "default": [{ "call": format!("s{}", level + 1) }] } }])
        };
        definitions = definitions.action(format!("s{level}"), sequence(calls, json!({})));
    }
    definitions
        .pipeline("o", pipeline(json!([{ "call": "mk" }, { "call": "s0" }])))
        .pipeline(
            "q",
            json!({
                "trigger": { "pr": { "head": "mintswarm/*", "events": ["checks_failed"] } },
                "state": "implementing",
                "calls": [{
                    "call": "use",
                    "with": { "plan": { "provided": "origin_run", "ref": "mk:plan" } },
                }],
            }),
        )
}

#[test]
fn a_cross_run_ref_through_repeated_sequences_is_judged_once_per_frame() {
    loads(repeated_sequences(10, false));
    let error = refused_with(
        run(repeated_sequences(10, true)),
        Phase::ASSIGNMENT,
        LoadErrorCode::CrossRunUnassigned,
    );
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Pipeline, "q")),
        "{error}"
    );
    assert_eq!(error.call_path.to_string(), "q/use", "{error}");
}

#[test]
fn cross_run_bindings_pay_each_time_they_are_checked() {
    let inputs: Map<String, Value> = (0..1_000)
        .map(|at| (format!("x{at}"), json!("plan")))
        .collect();
    let bound: Map<String, Value> = (0..1_000)
        .map(|at| {
            (
                format!("x{at}"),
                json!({ "provided": "origin_run", "ref": "s:plan" }),
            )
        })
        .collect();
    let inner = json!({ "call": "use", "with": bound });
    let draft = json!({ "call": "open_draft_pr", "with": { "body": "s:plan" } });
    let definitions = Definitions::new()
        .action("m", with_outcomes(2))
        .action("make", agent(json!({ "outputs": { "plan": "plan" } })))
        .action("use", agent(json!({ "inputs": inputs })))
        .pipeline(
            "o",
            pipeline(json!([{ "call": "make", "as": "s" }, { "call": "push", "after": [draft] }])),
        )
        .pipeline(
            "q",
            json!({
                "trigger": { "pr": { "head": "mintswarm/*", "events": ["checks_failed"] } },
                "state": "implementing",
                "calls": [nested_defaults(8, inner)],
            }),
        );
    let error = refused_with(
        run(definitions),
        Phase::ASSIGNMENT,
        LoadErrorCode::ExpansionTooLarge,
    );
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Pipeline, "q")),
        "{error}"
    );
    assert_eq!(
        error.call_path.to_string(),
        path_of(&[&["q"][..], &repeated("m", 8), &["use"]].concat()),
        "{error}"
    );
}

/// An agent action with the outputs `o0` to `o<count - 1>`, each a plan.
fn with_outputs(count: usize) -> Value {
    let outputs: Map<String, Value> = (0..count)
        .map(|at| (format!("o{at}"), json!("plan")))
        .collect();
    agent(json!({ "outputs": outputs }))
}

#[test]
fn carried_outputs_stop_at_the_budget() {
    let mut calls: Vec<Value> = (0..10)
        .map(|at| json!({ "call": "big", "as": format!("b{at}") }))
        .collect();
    let timeouts: Vec<Value> = (0..10_000)
        .map(|_| json!({ "after": "1d", "then": ["skip"] }))
        .collect();
    calls.push(json!({ "call": "h", "timeouts": timeouts }));
    let definitions = Definitions::new()
        .action("big", with_outputs(2_000))
        .action("h", human(&["yes", "no"]))
        .pipeline("p", pipeline(Value::Array(calls)));
    let error = refused_with(
        run(definitions),
        Phase::ASSIGNMENT,
        LoadErrorCode::ExpansionTooLarge,
    );
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Pipeline, "p")),
        "{error}"
    );
    assert_eq!(error.call_path.to_string(), "p/h", "{error}");
}

#[test]
fn exit_sets_share_their_outputs() {
    let mut definitions = Definitions::new()
        .action("big", with_outputs(100))
        .action("m", with_outcomes(100));
    for level in 0..20 {
        let calls = if level == 19 {
            json!([{ "call": "big" }])
        } else {
            json!([{ "call": format!("s{}", level + 1) }])
        };
        definitions = definitions.action(format!("s{level}"), sequence(calls, json!({})));
    }
    let outcomes: Vec<String> = (0..100).map(|at| format!("o{at}")).collect();
    let exits: Map<String, Value> = outcomes
        .iter()
        .map(|outcome| (outcome.clone(), json!([{ "exit": outcome }])))
        .collect();
    let definitions = definitions
        .action(
            "t",
            sequence(
                json!([{ "call": "s0" }, { "call": "m", "outcome": exits }]),
                json!({ "outcomes": outcomes }),
            ),
        )
        .pipeline(
            "p",
            pipeline(json!([{ "call": "t", "outcome": { "default": [] } }])),
        );
    let ir = loads(definitions);
    let frame = &ir.assignment.frames[&CallPath::parse("p/t").unwrap()];
    let first = &frame.exits[&Outcome::parse("o0").unwrap()].produced;
    let second = &frame.exits[&Outcome::parse("o1").unwrap()].produced;
    let mut deep = vec!["p", "t"];
    let levels: Vec<String> = (0..20).map(|level| format!("s{level}")).collect();
    deep.extend(levels.iter().map(String::as_str));
    deep.push("big");
    let output = (
        CallPath::parse(&deep.join("/")).unwrap(),
        Name::parse("o7").unwrap(),
    );
    let one = first.get(&output).expect("the first exit holds the output");
    let other = second
        .get(&output)
        .expect("the second exit holds the output");
    assert!(Arc::ptr_eq(one, other));
}

// Phases 8 and 10.

/// `depth` calls of `m`, each in the `after` hook of the one before.
fn nested_afters(depth: usize) -> Value {
    let mut call = json!({ "call": "m" });
    for _ in 1..depth {
        call = json!({ "call": "m", "after": [call] });
    }
    call
}

/// Actions `k0` to `k<depth - 1>` with the outcomes of `m`, each running the next in its own
/// `after` hook.
fn own_afters(depth: usize, outcomes: usize) -> Definitions {
    let mut definitions = Definitions::new();
    for at in 0..depth {
        let mut action = with_outcomes(outcomes);
        if at + 1 < depth {
            action["after"] = json!([{ "call": format!("k{}", at + 1) }]);
        }
        definitions = definitions.action(format!("k{at}"), action);
    }
    definitions.pipeline("p", pipeline(json!([{ "call": "k0" }])))
}

#[test]
fn nested_after_chains_stop_at_the_budget() {
    let definitions = Definitions::new()
        .action("m", with_outcomes(3))
        .pipeline("p", pipeline(json!([nested_afters(24)])));
    let error = refused_with(
        run(definitions),
        Phase::WELL_FORMED,
        LoadErrorCode::ExpansionTooLarge,
    );
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Pipeline, "p")),
        "{error}"
    );
    assert_eq!(
        error.call_path.to_string(),
        path_of(&[&["p"][..], &repeated("m", 24)].concat()),
        "{error}"
    );
    let error = refused_with(
        run(own_afters(24, 3)),
        Phase::WELL_FORMED,
        LoadErrorCode::ExpansionTooLarge,
    );
    let path: Vec<String> = (0..24).map(|at| format!("k{at}")).collect();
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Action, "k22")),
        "{error}"
    );
    assert_eq!(
        error.call_path.to_string(),
        format!("p/{}", path.join("/")),
        "{error}"
    );
}

#[test]
fn nested_after_chains_can_spend_the_budget_in_the_report() {
    let mut calls = vec![nested_afters(14)];
    calls.extend((0..200).map(|at| json!({ "call": "commit", "as": format!("c{at}") })));
    let definitions = Definitions::new()
        .action("m", with_outcomes(2))
        .pipeline("p", pipeline(Value::Array(calls)));
    let error = refused_with(
        run(definitions),
        Phase::REPORT,
        LoadErrorCode::ExpansionTooLarge,
    );
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Pipeline, "p")),
        "{error}"
    );
    assert_eq!(
        error.call_path.to_string(),
        path_of(&[&["p"][..], &repeated("m", 14)].concat()),
        "{error}"
    );
}

// Phase 9.

/// The context whose ceiling allows no capability.
fn allowing_none() -> LoadContext {
    let mut ceiling = Ceiling::open();
    ceiling.capabilities = Default::default();
    context().with_ceiling(ContextCeiling::Read(ceiling))
}

/// Agents `g0` to `g<count - 1>`, each declaring `shell`, each run by an action `r<n>` that the
/// assessment `j` calls, and `verdicts` calls of `check_verdict` on `j` in `p`, each below
/// `holders` nested calls; every name is padded to `length` characters.
fn agents_through_assessment(
    count: usize,
    verdicts: usize,
    holders: usize,
    length: usize,
) -> Definitions {
    let pad = |name: String| {
        if name.len() >= length {
            name
        } else {
            format!("{name}{}", "_".repeat(length - name.len()))
        }
    };
    let mut definitions = Definitions::new();
    let mut agents = Map::new();
    agents.insert("g".to_owned(), json!({}));
    let mut calls = Vec::new();
    for at in 0..count {
        let agent_name = pad(format!("g{at}"));
        let action = pad(format!("r{at}"));
        agents.insert(agent_name.clone(), json!({ "capabilities": ["shell"] }));
        definitions = definitions.action(
            action.clone(),
            json!({ "impl": { "kind": "agent", "agent": agent_name } }),
        );
        calls.push(json!({ "call": action }));
    }
    definitions.agents = Value::Object(agents);
    calls.push(json!({ "call": "assess" }));
    let verdict = |at: usize| {
        let mut call = json!({
            "call": "check_verdict",
            "as": pad(format!("v{at}")),
            "params": { "assessment": "j", "mode": "$setting.approval.x.mode" },
            "outcome": { "default": [] },
        });
        for level in 0..holders {
            call =
                json!({ "call": "commit", "as": pad(format!("h{at}_{level}")), "after": [call] });
        }
        call
    };
    let sites: Vec<Value> = (0..verdicts).map(verdict).collect();
    definitions
        .action("assess", judge())
        .action(
            "j",
            sequence(
                Value::Array(calls),
                json!({ "outputs": { "verdict": { "kind": "verdict", "from": "assess:verdict" } } }),
            ),
        )
        .pipeline("p", pipeline(Value::Array(sites)))
}

#[test]
fn agents_reached_through_assessments_stop_at_the_budget() {
    let error = refused_with(
        run_with(
            agents_through_assessment(1_000, 100, 0, 0),
            Phase::REPORT,
            allowing_none(),
        ),
        Phase::SECURITY,
        LoadErrorCode::ExpansionTooLarge,
    );
    // Each call keeps a place for each of the 1,000 agents, a step each.
    assert_eq!(
        error.entry,
        Some(EntryRef::new(EntryCategory::Pipeline, "p")),
        "{error}"
    );
    assert_eq!(error.call_path.to_string(), "p/v38", "{error}");
}

// Findings.

#[test]
fn long_lists_of_findings_are_cut() {
    // Duplicate names, each naming the others.
    let mut definitions = Definitions::new()
        .action("w", agent(json!({})))
        .pipeline("p", pipeline(json!([{ "call": "w" }])));
    for at in 0..2_000 {
        definitions.documents.push((
            format!("pipelines/d{at:04}.yaml"),
            json!({ "version": 1, "agents": { "g": {} } }),
        ));
    }
    let failure = run(definitions).expect_err("the load fails");
    assert_eq!(failure.phase, Phase::RESOLVE, "{}", failure.errors[0]);
    assert!(
        failure
            .errors
            .iter()
            .all(|error| error.code == LoadErrorCode::DuplicateName)
    );
    assert!(failure.errors.len() < 2_000);

    // Outside references below a long key.
    let refs: Map<String, Value> = (0..5_000)
        .map(|at| {
            (
                format!("p{at}"),
                json!({ "$ref": format!("https://example.com/s{at}.json") }),
            )
        })
        .collect();
    let bytes = schema(json!({ "$defs": { "k".repeat(100_000): { "properties": refs } } }));
    let failure = run(kinds_sharing(1, bytes)).expect_err("the load fails");
    assert_eq!(failure.phase, Phase::RESOLVE, "{}", failure.errors[0]);
    assert!(
        failure
            .errors
            .iter()
            .all(|error| error.code == LoadErrorCode::ExternalRef)
    );
    assert!(failure.errors.len() < 5_000);

    // Wrong cross-run refs, each judged in every origin.
    let mut definitions = cross_run_shape(300, 100, 2, "nope:plan");
    definitions.actions["use"] = agent(json!({ "inputs": { "x0": "plan", "x1": "plan" } }));
    let failure = run(definitions).expect_err("the load fails");
    assert_eq!(failure.phase, Phase::TYPECHECK, "{}", failure.errors[0]);
    assert!(
        failure
            .errors
            .iter()
            .all(|error| error.code == LoadErrorCode::CrossRunRef)
    );

    // Clashing triggers, a pair each.
    let mut definitions = Definitions::new();
    for at in 0..600 {
        let mut p = pipeline(json!([{ "call": "commit" }]));
        p["trigger"]["issue"]["labels"] = json!([format!("l{at}")]);
        definitions = definitions.pipeline(format!("p{at:03}"), p);
    }
    let failure = run(definitions).expect_err("the load fails");
    assert_eq!(failure.phase, Phase::WELL_FORMED, "{}", failure.errors[0]);
    assert!(
        failure
            .errors
            .iter()
            .all(|error| error.code == LoadErrorCode::AmbiguousTrigger)
    );
    assert!(failure.errors.len() < 179_700);

    // A ring of sequences, one cycle.
    let mut definitions = Definitions::new()
        .action("w", agent(json!({})))
        .pipeline("p", pipeline(json!([{ "call": "w" }])));
    for at in 0..2_500 {
        let next = format!("s{:04}", (at + 1) % 2_500);
        definitions = definitions.action(
            format!("s{at:04}"),
            sequence(json!([{ "call": next }]), json!({})),
        );
    }
    let failure = run(definitions).expect_err("the load fails");
    assert_eq!(failure.phase, Phase::EXPAND, "{}", failure.errors[0]);
    assert_eq!(failure.errors.len(), 1, "{}", failure.errors[0]);
    assert_eq!(failure.errors[0].code, LoadErrorCode::SequenceCycle);
    let message = &failure.errors[0].message;
    assert!(
        message.ends_with(" more"),
        "{}",
        &message[message.len() - 40..]
    );

    // Agents beyond the ceiling, each with the places that use it.
    let failure = run_with(
        agents_through_assessment(1_000, 20, 2, 100),
        Phase::REPORT,
        allowing_none(),
    )
    .expect_err("the load fails");
    assert_eq!(failure.phase, Phase::SECURITY, "{}", failure.errors[0]);
    assert!(
        failure
            .errors
            .iter()
            .all(|error| error.code == LoadErrorCode::CapabilityBeyondCeiling)
    );
    let places: usize = failure
        .errors
        .iter()
        .map(|error| usize::from(!error.call_path.0.is_empty()) + error.related.len())
        .sum();
    assert!(places < 20_000);
}

// Room below the budget.

#[test]
fn shapes_within_the_limits_compile() {
    let definitions = Definitions::new()
        .action("m", with_outcomes(2))
        .pipeline("p", pipeline(json!([nested_afters(12)])));
    loads(definitions);
    let definitions = Definitions::new().action("m", with_outcomes(2)).pipeline(
        "p",
        pipeline(json!([nested_defaults(11, json!({ "call": "m" }))])),
    );
    loads(definitions);
    let inputs: Map<String, Value> = (0..100)
        .map(|at| {
            (
                format!("i{at}"),
                json!({ "kind": "issue", "optional": true }),
            )
        })
        .collect();
    let bound: Map<String, Value> = (0..100)
        .map(|at| (format!("i{at}"), json!({ "provided": "issue" })))
        .collect();
    let calls: Vec<Value> = (0..300)
        .map(|at| json!({ "call": "r", "as": format!("r{at}"), "with": bound }))
        .collect();
    let definitions = Definitions::new()
        .action("r", agent(json!({ "inputs": inputs })))
        .pipeline("p", pipeline(Value::Array(calls)));
    loads(definitions);
}
