//! The built-in actions' typed signatures and the provider table, keyed by the names
//! [`reserved`](super::reserved) lists.
//!
//! [`BUILTIN_SIGNATURES`] gives each built-in of the closed catalogue its inputs, outputs,
//! load-time parameters, outcomes, fixed lifecycle state and effect lifetime, as the loader's type
//! check, well-formedness and lifecycle phases read them, and the executor of its job with whether
//! that job needs the run's worktree, as the engine plans it. [`PROVIDER_TABLE`] gives each provider
//! the kind it supplies and whether it bears a credential. Both are static data in
//! [`BUILTIN_ACTIONS`](super::reserved::BUILTIN_ACTIONS) and
//! [`PROVIDERS`](super::reserved::PROVIDERS) order. [`known_outcomes`] narrows a call site's
//! outcomes to the events an [`Events`](ParamType::Events) param names, and [`may_produce`]
//! tells whether such a call site's `refusal` output can be produced.

use std::collections::{BTreeMap, BTreeSet};

use super::events::{EVENT_NAMES, Event};
use super::{Name, ParamArg};
use crate::artefact::ArtefactKind;
use crate::projection::LifecycleState;

use ArtefactKind as K;
use Lifetime::{IrreversibleOnSuccess, Persistent, Resource, Revision};
use Owner::{EnclosingFrame, Interaction};

/// A kind a signature or a provider names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindRef {
    /// A registered built-in kind.
    Builtin(ArtefactKind),
    /// A kind no artefact kind registers but a provider supplies, such as `pr_diff`, by name.
    Provided(&'static str),
}

/// One type an input accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputType {
    /// Exactly this kind.
    Kind(KindRef),
    /// Any artefact kind, written `any`.
    Any,
    /// Any artefact kind whose frontmatter is this data-only kind's
    /// [`data_message`](ArtefactKind::data_message), written `any<plan_data>`: the kind itself, a
    /// custom kind whose `builtin` frontmatter names it, and a kind whose frontmatter message has
    /// a top-level field, not repeated, of that message, as `plan_data` and `design_data` hold
    /// `glossary_changes`.
    AnyData(ArtefactKind),
}

/// A named input of a built-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputSig {
    /// The input's name.
    pub name: &'static str,
    /// The types it accepts; more than one is a union, as in `any|pr_diff`.
    pub types: &'static [InputType],
    /// Whether a call site may leave it unbound.
    pub optional: bool,
}

/// The inputs of a built-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inputs {
    /// A fixed list.
    Fixed(&'static [InputSig]),
    /// The inputs of the action the named param holds, taken in the call site's flat `with`.
    OfParam(&'static str),
}

/// A named output of a built-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputSig {
    /// The output's name.
    pub name: &'static str,
    /// Its kind.
    pub kind: ArtefactKind,
    /// Whether the built-in may leave it unproduced.
    pub optional: bool,
}

/// The value type of a load-time parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamType {
    /// A scalar string.
    String,
    /// An action name, whose outputs include each of these names with its kind.
    Action {
        /// The outputs the named action must have.
        outputs: &'static [(&'static str, ArtefactKind)],
    },
    /// An approval mode, a literal or a `$setting` reference.
    Mode,
    /// An approval threshold, a literal or a `$setting` reference.
    Threshold,
    /// A non-empty list of event names from the [`events`](super::events) catalogue, which are
    /// also the call's outcomes.
    Events,
}

/// A load-time parameter of a built-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParamSig {
    /// The parameter's name.
    pub name: &'static str,
    /// Its value type.
    pub ty: ParamType,
    /// Whether a call site may leave it out.
    pub optional: bool,
}

/// Who owns a resource a built-in creates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// The frame that encloses the call site.
    EnclosingFrame,
    /// The call site's own interaction.
    Interaction,
}

/// The lifetime of a built-in's effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lifetime {
    /// No lasting effect; design §11 writes it "none".
    NoEffect,
    /// A resource the owner releases.
    Resource(Owner),
    /// An effect tied to one revision of its subject.
    Revision,
    /// An effect that outlives the run.
    Persistent,
    /// An effect that cannot be undone once it succeeds.
    IrreversibleOnSuccess,
}

/// Who takes the job of a call: the executor that `docs/architecture/job-queue.md` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Executor {
    /// Any plane instance.
    Plane,
    /// A runner the plane assigns it to.
    Runner,
    /// A person, through the UI, an MCP session or a tracker command.
    Interactive,
    /// An observed fact.
    External,
}

/// A built-in action's typed signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinSignature {
    /// The built-in's reserved name.
    pub name: &'static str,
    /// Its inputs.
    pub inputs: Inputs,
    /// Its outputs.
    pub outputs: &'static [OutputSig],
    /// Its load-time parameters.
    pub params: &'static [ParamSig],
    /// Optional parameters of which a call gives exactly one, empty when there are none.
    pub one_of: &'static [&'static str],
    /// Its outcomes.
    pub outcomes: &'static [&'static str],
    /// The lifecycle state it always runs in, when fixed in code.
    pub fixed_state: Option<LifecycleState>,
    /// Its effect's lifetime.
    pub lifetime: Lifetime,
    /// The executor of its job. No built-in is interactive.
    pub executor: Executor,
    /// Whether its job needs the run's worktree.
    pub worktree: bool,
}

/// The kind a provider supplies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    /// Always this kind.
    Kind(KindRef),
    /// The kind of the output its `ref` names.
    ByRef,
}

/// A provider: a named input the plane supplies from the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderEntry {
    /// The provider's reserved name.
    pub name: &'static str,
    /// The kind it supplies.
    pub kind: ProviderKind,
    /// Whether its value bears a credential.
    pub credential_bearing: bool,
}

const DONE: &[&str] = &["done"];
const CLEAN_HIT: &[&str] = &["clean", "hit"];

const fn sig(name: &'static str) -> BuiltinSignature {
    BuiltinSignature {
        name,
        inputs: Inputs::Fixed(&[]),
        outputs: &[],
        params: &[],
        one_of: &[],
        outcomes: DONE,
        fixed_state: None,
        lifetime: Lifetime::NoEffect,
        executor: Executor::Plane,
        worktree: false,
    }
}

impl BuiltinSignature {
    const fn with_inputs(self, inputs: &'static [InputSig]) -> Self {
        BuiltinSignature {
            inputs: Inputs::Fixed(inputs),
            ..self
        }
    }

    const fn with_inputs_of(self, param: &'static str) -> Self {
        BuiltinSignature {
            inputs: Inputs::OfParam(param),
            ..self
        }
    }

    const fn with_outputs(self, outputs: &'static [OutputSig]) -> Self {
        BuiltinSignature { outputs, ..self }
    }

    const fn with_params(self, params: &'static [ParamSig]) -> Self {
        BuiltinSignature { params, ..self }
    }

    /// A call gives exactly one of the optional parameters `one_of`.
    const fn with_one_of(self, one_of: &'static [&'static str]) -> Self {
        BuiltinSignature { one_of, ..self }
    }

    const fn with_outcomes(self, outcomes: &'static [&'static str]) -> Self {
        BuiltinSignature { outcomes, ..self }
    }

    const fn with_state(self, state: LifecycleState) -> Self {
        BuiltinSignature {
            fixed_state: Some(state),
            ..self
        }
    }

    const fn with_lifetime(self, lifetime: Lifetime) -> Self {
        BuiltinSignature { lifetime, ..self }
    }

    /// Its job runs on the runner, in the run's worktree.
    const fn on_runner_worktree(self) -> Self {
        BuiltinSignature {
            executor: Executor::Runner,
            worktree: true,
            ..self
        }
    }

    /// Its job runs on the runner, outside any job's worktree.
    const fn on_runner(self) -> Self {
        BuiltinSignature {
            executor: Executor::Runner,
            worktree: false,
            ..self
        }
    }

    /// Its job is an observed fact.
    const fn observed(self) -> Self {
        BuiltinSignature {
            executor: Executor::External,
            worktree: false,
            ..self
        }
    }
}

const fn kind(kind: ArtefactKind) -> InputType {
    InputType::Kind(KindRef::Builtin(kind))
}

const fn input(name: &'static str, types: &'static [InputType]) -> InputSig {
    InputSig {
        name,
        types,
        optional: false,
    }
}

const fn optional_input(name: &'static str, types: &'static [InputType]) -> InputSig {
    InputSig {
        name,
        types,
        optional: true,
    }
}

const fn output(name: &'static str, kind: ArtefactKind) -> OutputSig {
    OutputSig {
        name,
        kind,
        optional: false,
    }
}

const fn optional_output(name: &'static str, kind: ArtefactKind) -> OutputSig {
    OutputSig {
        name,
        kind,
        optional: true,
    }
}

const fn param(name: &'static str, ty: ParamType, optional: bool) -> ParamSig {
    ParamSig { name, ty, optional }
}

const fn provider_entry(name: &'static str, kind: ProviderKind) -> ProviderEntry {
    ProviderEntry {
        name,
        kind,
        credential_bearing: false,
    }
}

const fn provided(name: &'static str) -> ProviderKind {
    ProviderKind::Kind(KindRef::Provided(name))
}

const ANY: &[InputType] = &[InputType::Any];
const PLAN: InputSig = input("plan", &[InputType::AnyData(K::PlanData)]);
const DECOMPOSITION: InputSig = input("decomposition", &[InputType::AnyData(K::DecompositionData)]);
const RECORD: OutputSig = output("record", K::FloorRecord);
const PR: OutputSig = output("pr", K::PrRef);
const REASON: ParamSig = param("reason", ParamType::String, false);

/// The built-in actions' signatures, one per name in
/// [`BUILTIN_ACTIONS`](super::reserved::BUILTIN_ACTIONS), in its order.
pub const BUILTIN_SIGNATURES: [BuiltinSignature; 31] = [
    // A literal label, or a component whose label `tracker.components` builds (#2522).
    sig("add_label")
        .with_params(&[
            param("label", ParamType::String, true),
            param("component", ParamType::String, true),
        ])
        .with_one_of(&["label", "component"])
        .with_lifetime(Persistent),
    sig("assign")
        .with_params(&[REASON])
        .with_lifetime(Resource(Interaction)),
    sig("await_children")
        .with_state(LifecycleState::Implementing)
        .observed(),
    // Its outcomes are the events its `events` param names (`known_outcomes`).
    sig("await_event")
        .with_inputs(&[optional_input("pr", &[kind(K::PrRef)])])
        .with_outputs(&[optional_output("refusal", K::Refusal)])
        .with_params(&[param("events", ParamType::Events, false)])
        .with_outcomes(&EVENT_NAMES)
        .observed(),
    sig("build_package")
        .with_inputs(&[
            input("subject", ANY),
            optional_input("floor", &[kind(K::FloorRecord)]),
            optional_input("verdict", &[kind(K::Verdict)]),
        ])
        .with_outputs(&[output("package", K::ApprovalPackage)])
        .with_lifetime(Revision),
    sig("check_external_steps")
        .with_inputs(&[PLAN])
        .with_outcomes(&["some", "none"]),
    sig("check_review")
        .with_inputs(&[input(
            "subject",
            &[
                InputType::Any,
                InputType::Kind(KindRef::Provided("pr_diff")),
            ],
        )])
        .with_outcomes(&["current", "stale"]),
    sig("check_verdict")
        .with_inputs_of("assessment")
        .with_outputs(&[optional_output("verdict", K::Verdict)])
        .with_params(&[
            param(
                "assessment",
                ParamType::Action {
                    outputs: &[("verdict", K::Verdict)],
                },
                false,
            ),
            param("mode", ParamType::Mode, true),
            param("threshold", ParamType::Threshold, true),
        ])
        .with_outcomes(&["above_threshold", "below_threshold", "unsafe"])
        .with_lifetime(Revision),
    sig("close_issue").with_lifetime(Persistent),
    sig("commit").on_runner_worktree(),
    sig("decomposition_floor")
        .with_inputs(&[DECOMPOSITION])
        .with_outputs(&[RECORD])
        .with_outcomes(CLEAN_HIT),
    // On a following `stop` it receives every resource of the run (pipelines.md §6.7).
    sig("escalate")
        .with_params(&[param("reason", ParamType::String, true)])
        .with_lifetime(Resource(Interaction)),
    sig("file_tickets")
        .with_inputs(&[DECOMPOSITION])
        .with_outputs(&[output("tickets", K::TicketRefs)])
        .with_outcomes(&["done", "partial"])
        .with_lifetime(Resource(EnclosingFrame)),
    // It syncs the runner's own corpus, which is no job's checkout.
    sig("index_corpus").on_runner(),
    sig("land_glossary")
        .with_inputs(&[input("pr", &[kind(K::PrRef)])])
        .with_lifetime(Persistent),
    sig("landing_floor")
        .with_inputs(&[
            PLAN,
            input("diff", &[InputType::Kind(KindRef::Provided("pr_diff"))]),
        ])
        .with_outputs(&[output("candidate", K::Candidate), RECORD])
        .with_outcomes(CLEAN_HIT),
    sig("mark_pr_ready"),
    sig("merge")
        .with_inputs(&[input("candidate", &[kind(K::Candidate)])])
        .with_outcomes(&["done", "conflict", "checks_failed"])
        .with_state(LifecycleState::AwaitingMerge)
        .with_lifetime(IrreversibleOnSuccess),
    sig("merge_work_branch")
        .with_outputs(&[output("conflicts", K::Refusal)])
        .with_outcomes(&["clean", "conflicts"])
        .on_runner_worktree(),
    sig("open_draft_pr")
        .with_inputs(&[input("body", ANY)])
        .with_outputs(&[PR])
        .with_outcomes(&["done", "branch_gone"])
        .with_lifetime(Resource(EnclosingFrame)),
    sig("plan_floor")
        .with_inputs(&[PLAN])
        .with_outputs(&[RECORD])
        .with_outcomes(CLEAN_HIT),
    sig("post_comment")
        .with_inputs(&[input("body", ANY)])
        .with_lifetime(Revision),
    sig("post_review")
        .with_inputs(&[input("findings", &[kind(K::ReviewResult)])])
        .with_lifetime(Revision),
    sig("propose_glossary")
        .with_inputs(&[input("from", &[InputType::AnyData(K::GlossaryChanges)])])
        .with_outputs(&[PR])
        .with_lifetime(Resource(EnclosingFrame)),
    sig("publish")
        .with_inputs(&[input("artefact", ANY)])
        .with_lifetime(Revision),
    sig("push").on_runner_worktree(),
    sig("record_decisions")
        .with_inputs(&[
            input("record", &[kind(K::ApprovalRecord)]),
            input("triage", ANY),
        ])
        .with_lifetime(Persistent),
    sig("release_assignments").with_params(&[REASON]),
    sig("request_review"),
    sig("resolve_threads"),
    sig("set_issue_type")
        .with_params(&[param("type", ParamType::String, false)])
        .with_lifetime(Persistent),
];

/// The providers, one per name in [`PROVIDERS`](super::reserved::PROVIDERS), in its order. None
/// bears a credential.
pub const PROVIDER_TABLE: [ProviderEntry; 14] = [
    provider_entry("issue", provided("issue")),
    provider_entry("glossary", provided("glossary")),
    provider_entry("ancestor_decisions", provided("decisions")),
    provider_entry("tenets", provided("tenets")),
    provider_entry("memories", provided("memories")),
    provider_entry("corpus_seed", provided("corpus_seed")),
    provider_entry("memory_index", provided("memory_index")),
    provider_entry("pr_diff", provided("pr_diff")),
    provider_entry("pr_delta", provided("pr_delta")),
    provider_entry("kept_rounds", provided("kept_rounds")),
    provider_entry("comment", ProviderKind::Kind(KindRef::Builtin(K::Steer))),
    provider_entry("refusal", ProviderKind::Kind(KindRef::Builtin(K::Refusal))),
    provider_entry("previous_run", ProviderKind::ByRef),
    provider_entry("origin_run", ProviderKind::ByRef),
];

/// The signature of the built-in named `name`, `None` for any other name.
pub fn signature(name: &str) -> Option<&'static BuiltinSignature> {
    BUILTIN_SIGNATURES.iter().find(|entry| entry.name == name)
}

/// The known outcomes of a call site of the built-in `signature` with `params`. For a built-in
/// with an [`Events`](ParamType::Events) param, they are the catalogue's events the call site's
/// list names, in its order, each once, with names outside the catalogue dropped, and none when
/// the list is missing or not a list of strings; for any other built-in, its signature's outcomes.
pub fn known_outcomes(
    signature: &BuiltinSignature,
    params: &BTreeMap<Name, ParamArg>,
) -> Vec<&'static str> {
    let Some(events) = signature
        .params
        .iter()
        .find(|param| param.ty == ParamType::Events)
    else {
        return signature.outcomes.to_vec();
    };
    let mut known = Vec::new();
    let named = params
        .iter()
        .find(|(name, _)| name.as_str() == events.name)
        .map(|(_, value)| value);
    if let Some(ParamArg::Other(serde_json::Value::Array(items))) = named {
        for item in items {
            let Some(event) = item.as_str().and_then(Event::parse) else {
                continue;
            };
            if !known.contains(&event.as_str()) {
                known.push(event.as_str());
            }
        }
    }
    known
}

/// Whether a call site of the built-in `signature` with `params` may produce `output`. The
/// `refusal` output of a built-in with an [`Events`](ParamType::Events) param is produced only
/// when an event the call site names [carries a refusal](Event::carries_refusal); every other
/// output may be produced.
pub fn may_produce(
    signature: &BuiltinSignature,
    output: &OutputSig,
    params: &BTreeMap<Name, ParamArg>,
) -> bool {
    let events = signature
        .params
        .iter()
        .any(|param| param.ty == ParamType::Events);
    if !events || output.name != "refusal" {
        return true;
    }
    known_outcomes(signature, params)
        .into_iter()
        .filter_map(Event::parse)
        .any(Event::carries_refusal)
}

/// The provider named `name`, `None` for any other name.
pub fn provider(name: &str) -> Option<&'static ProviderEntry> {
    PROVIDER_TABLE.iter().find(|entry| entry.name == name)
}

/// The distinct names of the [`KindRef::Provided`] kinds the providers supply, sorted.
pub fn provided_kinds() -> impl Iterator<Item = &'static str> {
    let names: BTreeSet<&'static str> = PROVIDER_TABLE
        .iter()
        .filter_map(|entry| match entry.kind {
            ProviderKind::Kind(KindRef::Provided(name)) => Some(name),
            _ => None,
        })
        .collect();
    names.into_iter()
}
