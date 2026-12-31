//! The built-in actions' signatures and the provider table: their keys against the reserved
//! words, the kinds they name, and every row against design §11, or the decision that departs from it.

#![cfg(test)]

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_domain::ArtefactKind;
use mintswarm_domain::pipeline::builtins::{
    BUILTIN_SIGNATURES, BuiltinSignature, Executor, InputSig, InputType, Inputs, KindRef, Lifetime,
    Owner, PROVIDER_TABLE, ParamSig, ParamType, ProviderKind, known_outcomes, provided_kinds,
    provider, signature,
};
use mintswarm_domain::pipeline::reserved::{
    self, BUILTIN_ACTIONS, PROVIDERS, Reserved, reserved_words,
};
use mintswarm_domain::pipeline::{Name, Outcome, ParamArg, WorkState};
use mintswarm_domain::projection::LifecycleState;
use serde_json::json;

#[test]
fn signature_keys_equal_reserved_builtin_actions() {
    let names: Vec<&str> = BUILTIN_SIGNATURES.iter().map(|entry| entry.name).collect();
    let unique: BTreeSet<&str> = names.iter().copied().collect();
    assert_eq!(unique.len(), names.len(), "duplicate signature names");
    assert_eq!(unique, BUILTIN_ACTIONS.iter().copied().collect());
    for name in BUILTIN_ACTIONS {
        assert_eq!(signature(name).map(|entry| entry.name), Some(name));
    }
    assert!(signature("not_a_builtin").is_none());
}

#[test]
fn provider_keys_equal_reserved_providers() {
    let names: Vec<&str> = PROVIDER_TABLE.iter().map(|entry| entry.name).collect();
    let unique: BTreeSet<&str> = names.iter().copied().collect();
    assert_eq!(unique.len(), names.len(), "duplicate provider names");
    assert_eq!(unique, PROVIDERS.iter().copied().collect());
    for name in PROVIDERS {
        assert_eq!(provider(name).map(|entry| entry.name), Some(name));
    }
    assert!(provider("not_a_provider").is_none());
}

#[test]
fn reserved_builtin_kinds_equal_registered_kinds() {
    let reserved_kinds: BTreeSet<&str> = reserved_words()
        .filter(|word| reserved::reserved(word) == Some(Reserved::BuiltinKind))
        .collect();
    let registered: BTreeSet<&str> = ArtefactKind::ALL
        .iter()
        .filter(|kind| kind.is_data_only())
        .map(|kind| kind.as_str())
        .collect();
    assert_eq!(reserved_kinds, registered);
}

fn input_sigs(entry: &BuiltinSignature) -> &'static [InputSig] {
    match entry.inputs {
        Inputs::Fixed(inputs) => inputs,
        Inputs::OfParam(_) => &[],
    }
}

#[test]
fn table_kinds_are_registered() {
    let mut named: Vec<ArtefactKind> = Vec::new();
    let mut provided: Vec<&str> = Vec::new();
    for entry in &BUILTIN_SIGNATURES {
        for ty in input_sigs(entry).iter().flat_map(|input| input.types) {
            match *ty {
                InputType::Kind(KindRef::Builtin(kind)) => named.push(kind),
                InputType::Kind(KindRef::Provided(name)) => provided.push(name),
                InputType::AnyData(kind) => {
                    assert!(kind.data_message().is_some(), "{}", kind.as_str());
                    named.push(kind);
                }
                InputType::Any => {}
            }
        }
        named.extend(entry.outputs.iter().map(|output| output.kind));
        for param in entry.params {
            if let ParamType::Action { outputs } = param.ty {
                named.extend(outputs.iter().map(|(_, kind)| *kind));
            }
        }
    }
    for entry in &PROVIDER_TABLE {
        if let ProviderKind::Kind(KindRef::Builtin(kind)) = entry.kind {
            named.push(kind);
        }
    }
    for kind in named {
        assert!(
            kind.is_data_only(),
            "{} is not a built-in kind",
            kind.as_str()
        );
    }
    let supplied: BTreeSet<&str> = provided_kinds().collect();
    for name in provided {
        assert!(supplied.contains(name), "no provider supplies {name}");
    }
    for name in supplied {
        assert!(
            ArtefactKind::ALL.iter().all(|kind| kind.as_str() != name),
            "{name} is a registered kind"
        );
    }
}

#[test]
fn every_entry_is_complete() {
    for entry in &BUILTIN_SIGNATURES {
        assert!(!entry.outcomes.is_empty(), "{} has no outcome", entry.name);
        for outcome in entry.outcomes {
            assert!(Outcome::parse(outcome).is_ok(), "{}: {outcome}", entry.name);
        }
        if let Some(state) = entry.fixed_state {
            assert!(WorkState::STATES.contains(&state), "{}", entry.name);
        }
    }
    let fixed: Vec<(&str, LifecycleState)> = BUILTIN_SIGNATURES
        .iter()
        .filter_map(|entry| entry.fixed_state.map(|state| (entry.name, state)))
        .collect();
    assert_eq!(
        fixed,
        [
            ("await_children", LifecycleState::Implementing),
            ("merge", LifecycleState::AwaitingMerge),
        ]
    );
}

#[test]
fn builtin_executors_and_worktree_needs() {
    let on_runner_worktree = ["commit", "merge_work_branch", "push"];
    for entry in &BUILTIN_SIGNATURES {
        let expected = match entry.name {
            name if on_runner_worktree.contains(&name) => (Executor::Runner, true),
            "index_corpus" => (Executor::Runner, false),
            "await_children" | "await_event" => (Executor::External, false),
            _ => (Executor::Plane, false),
        };
        assert_eq!((entry.executor, entry.worktree), expected, "{}", entry.name);
        assert_ne!(entry.executor, Executor::Interactive, "{}", entry.name);
    }
}

fn render_type(ty: &InputType) -> String {
    match ty {
        InputType::Any => "any".to_owned(),
        InputType::AnyData(kind) => format!("any<{}>", kind.as_str()),
        InputType::Kind(KindRef::Builtin(kind)) => kind.as_str().to_owned(),
        InputType::Kind(KindRef::Provided(name)) => (*name).to_owned(),
    }
}

fn mark(optional: bool) -> &'static str {
    if optional { "?" } else { "" }
}

fn column(items: Vec<String>) -> String {
    if items.is_empty() {
        "-".to_owned()
    } else {
        items.join(", ")
    }
}

fn render_param(param: &ParamSig) -> String {
    let name = format!("{}{}", param.name, mark(param.optional));
    match param.ty {
        ParamType::String => name,
        ParamType::Action { outputs } => {
            let kinds: Vec<&str> = outputs.iter().map(|(_, kind)| kind.as_str()).collect();
            format!("{name} (action: {})", kinds.join(", "))
        }
        ParamType::Mode => format!("{name} (mode)"),
        ParamType::Threshold => format!("{name} (threshold)"),
        ParamType::Events => format!("{name} (events)"),
    }
}

fn render(entry: &BuiltinSignature) -> String {
    let inputs = match entry.inputs {
        Inputs::OfParam(param) => format!("{param}'s inputs"),
        Inputs::Fixed(inputs) => column(
            inputs
                .iter()
                .map(|input| {
                    let types: Vec<String> = input.types.iter().map(render_type).collect();
                    format!(
                        "{}: {}{}",
                        input.name,
                        types.join("|"),
                        mark(input.optional)
                    )
                })
                .collect(),
        ),
    };
    let outputs = column(
        entry
            .outputs
            .iter()
            .map(|output| {
                let kind = output.kind.as_str();
                format!("{}: {kind}{}", output.name, mark(output.optional))
            })
            .collect(),
    );
    let params = column(entry.params.iter().map(render_param).collect());
    let state = entry.fixed_state.map_or("-", |state| state.as_str());
    let lifetime = match entry.lifetime {
        Lifetime::NoEffect => "none",
        Lifetime::Resource(Owner::EnclosingFrame) => "resource, enclosing frame",
        Lifetime::Resource(Owner::Interaction) => "resource, its interaction",
        Lifetime::Revision => "revision",
        Lifetime::Persistent => "persistent",
        Lifetime::IrreversibleOnSuccess => "irreversible on success",
    };
    format!(
        "{} | {inputs} | {outputs} | {params} | {} | {state} | {lifetime}",
        entry.name,
        entry.outcomes.join(", ")
    )
}

/// Design §11's table, one row per built-in in `BUILTIN_ACTIONS` order: name, inputs, outputs,
/// params, outcomes, fixed state and lifetime. `check_verdict`'s `mode` and `threshold` follow the
/// #1242 decision that makes them call-site arguments, and its outcome `unsafe` is #2055's.
/// `add_label` is not in that table: its row is the q4 and q10 signature of #2522, `label` or
/// `component`, exactly one, checked at load.
/// Nor is `await_event`: its row follows #1403's design and its row in `pipelines.md`.
const DESIGN_11: [&str; 31] = [
    "add_label | - | - | label?, component? | done | - | persistent",
    "assign | - | - | reason | done | - | resource, its interaction",
    "await_children | - | - | - | done | implementing | none",
    "await_event | pr: pr_ref? | refusal: refusal? | events (events) | checks_passed, checks_failed, conflict, mergeable, approved, changes_requested, commented, merged, closed | - | none",
    "build_package | subject: any, floor: floor_record?, verdict: verdict? | package: approval_package | - | done | - | revision",
    "check_external_steps | plan: any<plan_data> | - | - | some, none | - | none",
    "check_review | subject: any|pr_diff | - | - | current, stale | - | none",
    "check_verdict | assessment's inputs | verdict: verdict? | assessment (action: verdict), mode? (mode), threshold? (threshold) | above_threshold, below_threshold, unsafe | - | revision",
    "close_issue | - | - | - | done | - | persistent",
    "commit | - | - | - | done | - | none",
    "decomposition_floor | decomposition: any<decomposition_data> | record: floor_record | - | clean, hit | - | none",
    "escalate | - | - | reason? | done | - | resource, its interaction",
    "file_tickets | decomposition: any<decomposition_data> | tickets: ticket_refs | - | done, partial | - | resource, enclosing frame",
    "index_corpus | - | - | - | done | - | none",
    "land_glossary | pr: pr_ref | - | - | done | - | persistent",
    "landing_floor | plan: any<plan_data>, diff: pr_diff | candidate: candidate, record: floor_record | - | clean, hit | - | none",
    "mark_pr_ready | - | - | - | done | - | none",
    "merge | candidate: candidate | - | - | done, conflict, checks_failed | awaiting merge | irreversible on success",
    "merge_work_branch | - | conflicts: refusal | - | clean, conflicts | - | none",
    "open_draft_pr | body: any | pr: pr_ref | - | done, branch_gone | - | resource, enclosing frame",
    "plan_floor | plan: any<plan_data> | record: floor_record | - | clean, hit | - | none",
    "post_comment | body: any | - | - | done | - | revision",
    "post_review | findings: review_result | - | - | done | - | revision",
    "propose_glossary | from: any<glossary_changes> | pr: pr_ref | - | done | - | resource, enclosing frame",
    "publish | artefact: any | - | - | done | - | revision",
    "push | - | - | - | done | - | none",
    "record_decisions | record: approval_record, triage: any | - | - | done | - | persistent",
    "release_assignments | - | - | reason | done | - | none",
    "request_review | - | - | - | done | - | none",
    "resolve_threads | - | - | - | done | - | none",
    "set_issue_type | - | - | type | done | - | persistent",
];

#[test]
fn design_11_rows() {
    let rendered: Vec<String> = BUILTIN_SIGNATURES.iter().map(render).collect();
    for (row, expected) in rendered.iter().zip(DESIGN_11) {
        assert_eq!(row, expected);
    }
    assert_eq!(rendered.len(), DESIGN_11.len());
}

#[test]
fn builtin_actions_hold_await_event() {
    assert_eq!(BUILTIN_ACTIONS.len(), 31);
    assert!(BUILTIN_ACTIONS.contains(&"await_event"));
}

fn params(entries: &[(&str, serde_json::Value)]) -> BTreeMap<Name, ParamArg> {
    entries
        .iter()
        .map(|(name, value)| {
            (
                Name::parse(name).unwrap(),
                serde_json::from_value(value.clone()).unwrap(),
            )
        })
        .collect()
}

#[test]
fn known_outcomes_narrow_to_the_named_events() {
    let await_event = signature("await_event").unwrap();
    let named = params(&[("events", json!(["merged", "nope", "conflict", "merged"]))]);
    assert_eq!(known_outcomes(await_event, &named), ["merged", "conflict"]);
    assert!(known_outcomes(await_event, &params(&[])).is_empty());
    assert!(known_outcomes(await_event, &params(&[("events", json!("merged"))])).is_empty());
    let merge = signature("merge").unwrap();
    assert_eq!(known_outcomes(merge, &params(&[])), merge.outcomes);
}

#[test]
fn check_verdict_params() {
    let entry = signature("check_verdict").unwrap();
    assert_eq!(entry.inputs, Inputs::OfParam("assessment"));
    assert_eq!(
        entry.params,
        [
            ParamSig {
                name: "assessment",
                ty: ParamType::Action {
                    outputs: &[("verdict", ArtefactKind::Verdict)],
                },
                optional: false,
            },
            ParamSig {
                name: "mode",
                ty: ParamType::Mode,
                optional: true,
            },
            ParamSig {
                name: "threshold",
                ty: ParamType::Threshold,
                optional: true,
            },
        ]
    );
}

#[test]
fn no_provider_bears_a_credential() {
    assert_eq!(PROVIDER_TABLE.len(), 14);
    for entry in &PROVIDER_TABLE {
        assert!(!entry.credential_bearing, "{}", entry.name);
    }
}

#[test]
fn provider_kinds() {
    let kind = |name: &str| provider(name).unwrap().kind;
    assert_eq!(
        kind("comment"),
        ProviderKind::Kind(KindRef::Builtin(ArtefactKind::Steer))
    );
    assert_eq!(
        kind("ancestor_decisions"),
        ProviderKind::Kind(KindRef::Provided("decisions"))
    );
    assert_eq!(
        kind("refusal"),
        ProviderKind::Kind(KindRef::Builtin(ArtefactKind::Refusal))
    );
    assert_eq!(kind("previous_run"), ProviderKind::ByRef);
    assert_eq!(kind("origin_run"), ProviderKind::ByRef);
}
