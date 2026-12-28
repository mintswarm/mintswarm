//! The pipeline loader: it checks a project's pipeline documents and their imported pipeline
//! packs in numbered phases, each returning every error it finds, over one intermediate
//! representation ([`Ir`]).
//!
//! The input is the project's documents and the given pipeline packs, each document already read
//! into a `serde_json::Value` with the file listing beside it, each listed file with the sha256 of
//! its bytes and the bytes themselves ([`LoadInput`]). The [`Driver`] runs
//! the phases in number order, the report phase last, and stops after the first phase that found
//! errors. Phase 1 deserialises each document entry by entry; phase 2 refuses reserved names,
//! merges the project and its imported packs into one namespace per category, writes each pack
//! entry's local file references in full, lists the files the namespace references, resolves
//! calls, agents, file references and imports, and compiles every served custom kind's
//! `frontmatter.schema` from its bytes, refusing one that is not JSON Schema 2020-12 or refers
//! outside itself; phase 3 checks every call site's load-time values,
//! refuses a cycle in sequence nesting, and expands each pipeline into the call-path table
//! ([`CallTable`]), every `$param.<name>` substituted; phase 4 type-checks every call occurrence
//! of the table against the namespace, the built-in signatures, the context's tracker action
//! names and its factory settings, resolves each built-in's mode and threshold arguments, and
//! checks every kind's outcome field, every action's evidence declaration, every human
//! action's `approves` list and every agent's `inject`, refusing
//! `origin_run` in a pipeline with no opening run; phase 5 checks routing and resolves every call occurrence's routing per outcome and status
//! into the routing table ([`RoutingTable`]); phase 6 checks termination: a guard on every
//! backward transfer, counter rank, the shape of `exceeded` chains and an acyclic invocation
//! graph, and records each call list's counters and ranks in the loop table ([`LoopTable`]);
//! phase 7 checks definite assignment and revision position over the resolved routing, every
//! binding and template placeholder against the outputs assigned on the paths to its reader and
//! every cross-run ref in each candidate origin that reaches its provider, and records each frame
//! instance's per-exit assigned sets in the assignment table ([`AssignmentTable`]), with each
//! sequence instance's declared outputs left unassigned on `done`; phase 8 checks
//! well-formedness: every call occurrence reachable in the report's flow graph, a way out of
//! every human call, every required sequence output assigned on `done`, unambiguous issue
//! triggers, and `pr` triggers whose keys stand together and whose `check` names a check the
//! program carries; phase 9 checks that no credential-bearing provider of the provider table reaches a
//! `command` action, directly, through `$in.<name>`, a template placeholder or `check_verdict`'s
//! assessment, and that every agent's capabilities are within the context's ceiling, an agent
//! beyond it named once with every call path that uses it, through an assessment too; the report phase, phase 10, resolves the lifecycle state of every non-sequence call occurrence, refusing one
//! that resolves to none, and records each pipeline's [`LoadReport`]: the safeguards it leaves
//! out, its `dangerously-auto` call sites and its states by call path.
//!
//! A load is held inside fixed limits, whatever the definitions hold: an entry nests
//! at most [`MAX_ENTRY_NESTING`] mappings and lists, and a document's path holds at most
//! [`MAX_DOCUMENT_PATH`] characters (phase 1); the expansion makes at most [`MAX_CALLS`] calls,
//! nested at most [`MAX_CALL_DEPTH`] deep (phase 3); everything phases 2 to 10 follow or copy
//! that can multiply pays from one budget of [`MAX_WORK`] units, before it is made; and a phase
//! keeps errors until their text passes [`MAX_FINDINGS_TEXT`] bytes. Past a limit the load stops
//! with one `too_many_calls`, `nested_too_deep` or `expansion_too_large` that names the place.
//!
//! [`compile`] runs the standard load and builds the [`CompiledProgram`] from the IR. It holds:
//! one entry per call path, with each occurrence's site, routing, action instance and resolved
//! `check_verdict` arguments, and its guards and state once per call list it runs in
//! ([`ProgramPlace`]); each call list's sites and counters, keyed by its path and the sequence
//! call site that expands it ([`ProgramFrameKey`]); the namespace's actions, agents and custom
//! kinds; the [`KindCheck`] of every output of every namespace action and called built-in; each
//! pipeline's trigger and state; each pipeline's load report; the context's resolved
//! settings; and the manifest of every file the merged namespace references, each with the
//! sha256 its listing gives. Its canonical bytes and their sha256 are what the pin and the engine
//! share; the check tool's context leaves out the repository documents' keys, so its program
//! differs from the pin's when a repository document holds them.
//!
//! A program is read back from its canonical bytes ([`CompiledProgram::from_canonical_bytes`]).
//! In it, [`CompiledProgram::frame`] finds a call list by its key and
//! [`CompiledProgram::occurrence`] an occurrence by its path, site, reach and limit level. Neither
//! names one call, since calls of different chains share an occurrence: a [`CallPlace`] does, and
//! [`CompiledProgram::resolve_place`] follows one to its call, its occurrence, the entries that
//! follow it and the frame it expands to. [`CompiledProgram::read_scope`] says which call list and
//! inputs the references of that call read, and from where, as phase 7 decides it.

mod assignment;
mod capabilities;
mod driver;
mod expand;
mod graph;
mod kind_schemas;
mod kinds;
mod limits;
mod origins;
mod outcomes;
mod params;
mod parse;
mod place;
mod program;
mod report;
mod resolve;
mod routing;
mod security;
mod settings;
mod termination;
mod typecheck;
mod walk;
mod wellformed;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde_json::Value;

pub use assignment::{AssignmentTable, BindingRead, Direction, ExitSet, FrameAssignment};
pub use driver::{
    Check, Defined, Driver, GivenPack, Ir, Namespace, ParsedDocument, Phase, ResolvedCall, Target,
};
pub use expand::{CallTable, ExpandedCall};
pub use graph::cycles;
pub use kind_schemas::KindSchema;
pub use limits::{
    MAX_CALL_DEPTH, MAX_CALLS, MAX_DOCUMENT_PATH, MAX_ENTRY_NESTING, MAX_FINDINGS_TEXT, MAX_WORK,
};
pub use place::{CallPlace, Holder, PlaceChain, PlaceError, PlaceStep, PlacedCall, ReadScope};
pub use program::{
    CompiledProgram, DataMessage, FileOrigin, FrontmatterCheck, KindCheck, ProgramCall,
    ProgramEntry, ProgramFile, ProgramFrame, ProgramFrameKey, ProgramGuard, ProgramPipeline,
    ProgramPlace, ProgramReadError, ProgramVerdict, RepositorySettings, ResolvedSettings, Sha256,
};
pub use report::{AutoCall, LeftOut, LoadReport, Safeguard, StatedCall};
pub(crate) use resolve::site_name;
pub use routing::{Route, RouteSource, RoutedCall, Routing, RoutingTable};
pub use security::credentials_under_command;
pub use settings::{Resolved, VerdictCall};
pub use termination::{CallListLoops, Counter, LoopTable, Transfer};
pub use walk::{LimitLevel, Reach};
#[cfg(feature = "test-fixtures")]
pub use walk::{Slot, WalkedCall, walked_calls};

use super::document::{PackName, PackWord, SemVer};
use super::refs::CallPath;
use super::schema::SchemaReference;
use crate::permissions::Ceiling;

/// Where a file comes from: the project's definitions location, or a given pipeline pack.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Origin {
    /// The project's definitions location.
    Project,
    /// A pipeline pack, at the version its `pack.yaml` gives.
    Pack {
        /// The pack, `@<owner>/<pack>`.
        name: PackName,
        /// Its release version.
        version: SemVer,
    },
    /// A given pack whose `pack.yaml` gives no readable name or version: the owner and the
    /// pack's index among the given packs.
    UnreadPack {
        /// The pack's owner.
        owner: PackWord,
        /// Its index in [`LoadInput::packs`].
        index: usize,
    },
}

/// A file: its origin and its path there, relative to the definitions location or the pack's
/// root.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceFile {
    /// Where it comes from.
    pub origin: Origin,
    /// Its `/`-separated path in its origin.
    pub path: String,
}

impl SourceFile {
    /// A file of the project's definitions location.
    pub fn project(path: impl Into<String>) -> SourceFile {
        SourceFile {
            origin: Origin::Project,
            path: path.into(),
        }
    }
}

impl fmt::Display for SourceFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.origin {
            Origin::Project => f.write_str(&self.path),
            Origin::Pack { name, version } => write!(f, "{name}@{version}/{}", self.path),
            Origin::UnreadPack { owner, index } => {
                write!(f, "@{owner}/<given pack {index}>/{}", self.path)
            }
        }
    }
}

/// A set of documents, each a path and its value, with the listing of every file and the files'
/// bytes beside them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DocumentSet {
    /// The documents, each its path and its value.
    pub documents: Vec<(String, Value)>,
    /// Every file, its `/`-separated path to the lowercase hex sha256 of its bytes.
    pub listing: BTreeMap<String, String>,
    /// The bytes of the listed files, by path; phase 2 reads a kind's `frontmatter.schema` from
    /// here.
    pub contents: BTreeMap<String, Vec<u8>>,
}

/// A given pipeline pack: its owner, its `pack.yaml`, its documents, its listing and its files'
/// bytes, paths relative to the pack's root.
#[derive(Debug, Clone, PartialEq)]
pub struct PackInput {
    /// The pack's owner, the first word of `@<owner>/<pack>`.
    pub owner: PackWord,
    /// Its `pack.yaml`.
    pub manifest: Value,
    /// Its documents, each its path and its value.
    pub documents: Vec<(String, Value)>,
    /// Every file, its `/`-separated path to the lowercase hex sha256 of its bytes.
    pub listing: BTreeMap<String, String>,
    /// The bytes of the listed files, by path.
    pub contents: BTreeMap<String, Vec<u8>>,
}

/// The loader's input: the project's documents and the given pipeline packs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LoadInput {
    /// The project's documents.
    pub project: DocumentSet,
    /// The given pipeline packs; only those an import matches join the namespace.
    pub packs: Vec<PackInput>,
}

/// The project's ceiling as the loader's context holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextCeiling {
    /// The ceiling; the open one for a project without a `ceiling.yaml`.
    Read(Ceiling),
    /// Why the project's `ceiling.yaml` was refused.
    Refused(String),
}

impl Default for ContextCeiling {
    fn default() -> ContextCeiling {
        ContextCeiling::Read(Ceiling::open())
    }
}

/// The path of the ceiling, relative to the definitions location.
const CEILING_FILE: &str = "ceiling.yaml";

/// What the loader reads besides its input: the tracker action names, the settings tree and the
/// ceiling the checks read, and the resolved settings [`compile`] copies into the program. Later phases add
/// fields; `crates/config` builds it from a project's config.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct LoadContext {
    /// The names of the project's tracker actions, the keys of `tracker.actions`, which a human
    /// action's `who` names.
    pub tracker_actions: BTreeSet<String>,
    /// The factory settings tree, `settings.yaml` as read, which a `$setting.<path>` argument
    /// names; null when none is given.
    pub settings: Value,
    /// The settings the compiled program reads: `pipeline.agent`, `pipeline.non_production` and
    /// the `pipeline.gates` keys, each from its home document; empty when none is given.
    pub resolved: ResolvedSettings,
    /// The project's ceiling, or why its file was refused; the open one when none is given.
    pub ceiling: ContextCeiling,
}

impl LoadContext {
    /// The context with `names` as its tracker action names, in place of those it held.
    pub fn with_tracker_actions(
        mut self,
        names: impl IntoIterator<Item = impl Into<String>>,
    ) -> LoadContext {
        self.tracker_actions = names.into_iter().map(Into::into).collect();
        self
    }

    /// The context with `settings` as its factory settings tree, in place of the one it held.
    pub fn with_settings(mut self, settings: Value) -> LoadContext {
        self.settings = settings;
        self
    }

    /// The context with `resolved` as the settings the program reads, in place of those it held.
    pub fn with_resolved_settings(mut self, resolved: ResolvedSettings) -> LoadContext {
        self.resolved = resolved;
        self
    }

    /// The context with `ceiling` as the project's ceiling, in place of the one it held.
    pub fn with_ceiling(mut self, ceiling: ContextCeiling) -> LoadContext {
        self.ceiling = ceiling;
        self
    }

    /// The `bad_ceiling` error of a context whose `ceiling.yaml` was refused.
    pub fn bad_ceiling(&self) -> Option<LoadError> {
        match &self.ceiling {
            ContextCeiling::Read(_) => None,
            ContextCeiling::Refused(reason) => Some(LoadError::new(
                LoadErrorCode::BadCeiling,
                SourceFile::project(CEILING_FILE),
                format!("the project's ceiling is refused: {reason}"),
            )),
        }
    }
}

/// The stable code of a [`LoadError`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LoadErrorCode {
    /// A document that is not a mapping.
    NotAMapping,
    /// A top-level key outside the six.
    UnknownKey,
    /// A document without `version`.
    MissingVersion,
    /// A section, an entry or a `version` its type refuses.
    InvalidEntry,
    /// A reserved word as an entry name or an `as:` name.
    ReservedName,
    /// A name defined twice in one category.
    DuplicateName,
    /// A call or a reference to a name nothing defines.
    MissingName,
    /// A file reference absent from its listing, or a listed kind schema whose bytes the input
    /// does not hold.
    MissingFile,
    /// A listed file whose bytes do not hash to the sha256 its listing gives.
    DigestMismatch,
    /// A kind schema that is not a valid JSON Schema 2020-12 document: not JSON, another
    /// dialect, refused by the meta-schema, or failing to build.
    InvalidSchema,
    /// A `$ref` or `$dynamicRef` of a kind schema that does not start with `#`.
    ExternalRef,
    /// An import or a pack reference no given pack satisfies.
    MissingPack,
    /// Two given packs for one import, or two imports of one pack with different tags.
    DuplicatePack,
    /// An import whose tag names another pack.
    TagMismatch,
    /// An `imports` entry inside a pipeline pack's document.
    PackImport,
    /// A declared load-time parameter a call site does not give.
    MissingParam,
    /// A value for a parameter the called action does not declare, or a `$param.<name>` its
    /// holder does not declare.
    UnknownParam,
    /// A load-time value, or a `$param.<name>`, of a form its position refuses.
    ParamForm,
    /// Two call sites of one call list with the same name.
    DuplicateCallPath,
    /// A sequence that calls itself, directly or through other sequences.
    SequenceCycle,
    /// A bound source whose kind the input does not accept.
    KindMismatch,
    /// A declared kind name that resolves to no kind, or a `builtin` frontmatter that names no
    /// built-in data-only kind.
    UnknownKind,
    /// A `{ provided: <name> }` that names no provider.
    UnknownProvider,
    /// A `ref` on a provider that takes none, or none on one that needs it.
    ProviderRef,
    /// An artefact reference or a `$in.<name>` that names nothing its frame defines.
    UnknownReference,
    /// A required input a call site leaves unbound.
    MissingInput,
    /// A binding for an input the called action does not declare.
    UnknownInput,
    /// An action named by a `type: action` value that lacks a required output or its kind.
    ActionOutputs,
    /// An outcome key the called action cannot return.
    UnknownOutcome,
    /// An event list call site, as `await_event`'s, whose `events` is missing or empty.
    NoEvents,
    /// A name in an event list outside the event catalogue.
    UnknownEvent,
    /// A name an event list gives twice.
    DuplicateEvent,
    /// An outcome key of an event list call site that its `events` does not name.
    UnnamedEvent,
    /// A single `timeout:` on an event list call site, which takes step-list `timeouts`.
    TimeoutForm,
    /// A human action's `who` that names no tracker action of the context.
    UnknownTrackerAction,
    /// A cross-run ref that a candidate origin pipeline lacks or types otherwise, or that has no
    /// candidate origin, or none that reaches its provider.
    CrossRunRef,
    /// A `$setting.<path>` argument whose path the context's settings do not hold.
    UnknownSetting,
    /// A mode or threshold argument, literal or read through a `$setting.<path>`, whose value is
    /// not of the parameter's type.
    ParamType,
    /// An outcome of a called sequence that its call site leaves unrouted.
    UnroutedOutcome,
    /// A `restart`, `skip_to`, `rounds` `from` or `reset` naming no call site of its call list.
    UnknownPosition,
    /// A `restart` to a later call site, or a `skip_to` to the same or an earlier one.
    WrongDirection,
    /// A `restart`, `skip_to` or `exit` in an action's own chains.
    PositionalInAction,
    /// A control expression before the last entry of its chain.
    ControlNotLast,
    /// A `reset` in a chain that does not end in a backward transfer.
    MisplacedReset,
    /// A `do_step` other than as an outcome of a human action reached from an `exceeded` chain.
    MisplacedDoStep,
    /// A control expression in a trigger's `limit.exceeded` chain or below it.
    LimitControl,
    /// A backward transfer whose target has no `rounds` entry `from` the transfer's root.
    UnguardedTransfer,
    /// A `reset` naming a counter that no `rounds` entry of the call list defines.
    UnknownCounter,
    /// A `reset` of a counter ranked equal to or above the counter its chain's transfer consumes.
    ResetRank,
    /// `exceeded` chains whose guarded transfers re-enter their own loop, directly or in a ring.
    ExceededReentry,
    /// An action that runs itself, through calls or action-valued parameters.
    InvocationCycle,
    /// A required input bound to a reference that may be absent or stale on some path to it.
    UnassignedInput,
    /// An optional input bound to a reference that no path to it produces.
    UnproducedInput,
    /// An output's `required_when` that names no input of its action.
    UnknownRequiredWhen,
    /// A cross-run ref that may be unassigned on some path of a candidate origin to its
    /// provider point.
    CrossRunUnassigned,
    /// A non-sequence action that resolves to no lifecycle state: it declares none, and neither
    /// does an enclosing sequence nor the pipeline.
    NoState,
    /// A call site that no path from the pipeline's entries reaches.
    UnreachableCall,
    /// A human call whose every outcome routes back to the same call.
    NoWayOut,
    /// A required declared output of a sequence that a path to its `done` leaves unassigned.
    UnassignedSequenceOutput,
    /// Two issue triggers on one type whose label sets are neither nested nor equal, or are
    /// equal with a different trust.
    AmbiguousTrigger,
    /// Two issue triggers with the same type, labels and trust.
    DuplicateTrigger,
    /// A `pr` trigger whose keys do not stand together: events of two classes, or a `check`,
    /// `action` or `sender` its events refuse or require.
    TriggerKeys,
    /// A `pr` trigger's `check` that no `check` key of a call outside the check-event pipelines
    /// carries.
    UnknownCheck,
    /// A `{ provided: origin_run }` in a pipeline whose trigger has no opening run.
    NoOpeningRun,
    /// A credential-bearing provider bound, directly or through inputs, to a `command` action.
    CredentialUnderCommand,
    /// An agent that declares a capability outside the ceiling's `capabilities`.
    CapabilityBeyondCeiling,
    /// A `ceiling.yaml` that is no ceiling document, or that is not a plain file.
    BadCeiling,
    /// A kind's `outcome` field without an enum of strings at `properties.<field>.enum` of its
    /// schema, or a kind with an `outcome` field and no schema frontmatter.
    OutcomeEnum,
    /// A value of a kind's outcome enum that an agent, command or human action outputting the
    /// kind does not declare as an outcome.
    UndeclaredOutcome,
    /// An action with more than one required output whose kind has an outcome field.
    OutcomeOutputs,
    /// An `evidence` subject that names neither an input of the action nor a provider.
    EvidenceSubject,
    /// An `evidence` subject of none of the kinds the rule binds: an artefact, `pr_diff` or
    /// `review_result`.
    EvidenceKind,
    /// An `evidence` `pass` outcome the action does not declare.
    EvidenceOutcome,
    /// A human action's `approves` entry that is not one of its outcomes.
    ApprovesOutcome,
    /// A human action whose every outcome is in `approves`, leaving a held approval no way on.
    ApprovesAll,
    /// An action output of a provided kind, which the plane supplies and no action writes.
    ProvidedOutput,
    /// Definitions that expand to more than [`MAX_CALLS`] calls in one load.
    TooManyCalls,
    /// An entry that nests more than [`MAX_ENTRY_NESTING`] mappings and lists, or calls nested,
    /// or held open together in phase 7, more than [`MAX_CALL_DEPTH`] deep.
    NestedTooDeep,
    /// Definitions whose load spends more than [`MAX_WORK`] units.
    ExpansionTooLarge,
}

impl LoadErrorCode {
    /// The code as written in a report.
    pub fn as_str(self) -> &'static str {
        match self {
            LoadErrorCode::NotAMapping => "not_a_mapping",
            LoadErrorCode::UnknownKey => "unknown_key",
            LoadErrorCode::MissingVersion => "missing_version",
            LoadErrorCode::InvalidEntry => "invalid_entry",
            LoadErrorCode::ReservedName => "reserved_name",
            LoadErrorCode::DuplicateName => "duplicate_name",
            LoadErrorCode::MissingName => "missing_name",
            LoadErrorCode::MissingFile => "missing_file",
            LoadErrorCode::DigestMismatch => "digest_mismatch",
            LoadErrorCode::InvalidSchema => "invalid_schema",
            LoadErrorCode::ExternalRef => "external_ref",
            LoadErrorCode::MissingPack => "missing_pack",
            LoadErrorCode::DuplicatePack => "duplicate_pack",
            LoadErrorCode::TagMismatch => "tag_mismatch",
            LoadErrorCode::PackImport => "pack_import",
            LoadErrorCode::MissingParam => "missing_param",
            LoadErrorCode::UnknownParam => "unknown_param",
            LoadErrorCode::ParamForm => "param_form",
            LoadErrorCode::DuplicateCallPath => "duplicate_call_path",
            LoadErrorCode::SequenceCycle => "sequence_cycle",
            LoadErrorCode::KindMismatch => "kind_mismatch",
            LoadErrorCode::UnknownKind => "unknown_kind",
            LoadErrorCode::UnknownProvider => "unknown_provider",
            LoadErrorCode::ProviderRef => "provider_ref",
            LoadErrorCode::UnknownReference => "unknown_reference",
            LoadErrorCode::MissingInput => "missing_input",
            LoadErrorCode::UnknownInput => "unknown_input",
            LoadErrorCode::ActionOutputs => "action_outputs",
            LoadErrorCode::UnknownOutcome => "unknown_outcome",
            LoadErrorCode::NoEvents => "no_events",
            LoadErrorCode::UnknownEvent => "unknown_event",
            LoadErrorCode::DuplicateEvent => "duplicate_event",
            LoadErrorCode::UnnamedEvent => "unnamed_event",
            LoadErrorCode::TimeoutForm => "timeout_form",
            LoadErrorCode::UnknownTrackerAction => "unknown_tracker_action",
            LoadErrorCode::CrossRunRef => "cross_run_ref",
            LoadErrorCode::UnknownSetting => "unknown_setting",
            LoadErrorCode::ParamType => "param_type",
            LoadErrorCode::UnroutedOutcome => "unrouted_outcome",
            LoadErrorCode::UnknownPosition => "unknown_position",
            LoadErrorCode::WrongDirection => "wrong_direction",
            LoadErrorCode::PositionalInAction => "positional_in_action",
            LoadErrorCode::ControlNotLast => "control_not_last",
            LoadErrorCode::MisplacedReset => "misplaced_reset",
            LoadErrorCode::MisplacedDoStep => "misplaced_do_step",
            LoadErrorCode::LimitControl => "limit_control",
            LoadErrorCode::UnguardedTransfer => "unguarded_transfer",
            LoadErrorCode::UnknownCounter => "unknown_counter",
            LoadErrorCode::ResetRank => "reset_rank",
            LoadErrorCode::ExceededReentry => "exceeded_reentry",
            LoadErrorCode::InvocationCycle => "invocation_cycle",
            LoadErrorCode::UnassignedInput => "unassigned_input",
            LoadErrorCode::UnproducedInput => "unproduced_input",
            LoadErrorCode::UnknownRequiredWhen => "unknown_required_when",
            LoadErrorCode::CrossRunUnassigned => "cross_run_unassigned",
            LoadErrorCode::NoState => "no_state",
            LoadErrorCode::UnreachableCall => "unreachable_call",
            LoadErrorCode::NoWayOut => "no_way_out",
            LoadErrorCode::UnassignedSequenceOutput => "unassigned_sequence_output",
            LoadErrorCode::AmbiguousTrigger => "ambiguous_trigger",
            LoadErrorCode::DuplicateTrigger => "duplicate_trigger",
            LoadErrorCode::TriggerKeys => "trigger_keys",
            LoadErrorCode::UnknownCheck => "unknown_check",
            LoadErrorCode::NoOpeningRun => "no_opening_run",
            LoadErrorCode::CredentialUnderCommand => "credential_under_command",
            LoadErrorCode::CapabilityBeyondCeiling => "capability_beyond_ceiling",
            LoadErrorCode::BadCeiling => "bad_ceiling",
            LoadErrorCode::OutcomeEnum => "outcome_enum",
            LoadErrorCode::UndeclaredOutcome => "undeclared_outcome",
            LoadErrorCode::OutcomeOutputs => "outcome_outputs",
            LoadErrorCode::EvidenceSubject => "evidence_subject",
            LoadErrorCode::EvidenceKind => "evidence_kind",
            LoadErrorCode::EvidenceOutcome => "evidence_outcome",
            LoadErrorCode::ApprovesOutcome => "approves_outcome",
            LoadErrorCode::ApprovesAll => "approves_all",
            LoadErrorCode::ProvidedOutput => "provided_output",
            LoadErrorCode::TooManyCalls => "too_many_calls",
            LoadErrorCode::NestedTooDeep => "nested_too_deep",
            LoadErrorCode::ExpansionTooLarge => "expansion_too_large",
        }
    }
}

impl fmt::Display for LoadErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The category of an entry an error names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum EntryCategory {
    /// A document's `version`.
    Version,
    /// An agent, under `agents`.
    Agent,
    /// A custom kind, under `artefacts`.
    Kind,
    /// An action, under `actions`.
    Action,
    /// A pipeline, under `pipelines`.
    Pipeline,
    /// An entry under `imports`.
    Import,
    /// A top-level key.
    Section,
    /// A pack's `pack.yaml`, or one of its `documents`.
    Manifest,
}

impl EntryCategory {
    /// The category as written in a report.
    pub fn as_str(self) -> &'static str {
        match self {
            EntryCategory::Version => "version",
            EntryCategory::Agent => "agent",
            EntryCategory::Kind => "kind",
            EntryCategory::Action => "action",
            EntryCategory::Pipeline => "pipeline",
            EntryCategory::Import => "import",
            EntryCategory::Section => "section",
            EntryCategory::Manifest => "manifest",
        }
    }
}

/// An entry of a document: its category and its name as written.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EntryRef {
    /// Its category.
    pub category: EntryCategory,
    /// Its name, key or path as written.
    pub name: String,
}

impl EntryRef {
    /// The entry `name` of `category`.
    pub fn new(category: EntryCategory, name: impl Into<String>) -> EntryRef {
        EntryRef {
            category,
            name: name.into(),
        }
    }
}

impl fmt::Display for EntryRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.category.as_str(), self.name)
    }
}

/// One error a phase found: its code, the file, the entry and the call path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct LoadError {
    /// Its stable code.
    pub code: LoadErrorCode,
    /// The file it concerns.
    pub file: SourceFile,
    /// The entry it concerns, when one does.
    pub entry: Option<EntryRef>,
    /// The call path it concerns; empty where none applies.
    pub call_path: CallPath,
    /// The other places it concerns, such as the other definitions of a duplicate name.
    pub related: Vec<(SourceFile, CallPath)>,
    /// The schema reference it concerns: set on an `external_ref`, `None` on every other error.
    pub reference: Option<SchemaReference>,
    /// What is wrong.
    pub message: String,
}

impl LoadError {
    /// An error of `code` in `file`, with no entry, an empty call path and nothing related.
    pub fn new(code: LoadErrorCode, file: SourceFile, message: impl Into<String>) -> LoadError {
        LoadError {
            code,
            file,
            entry: None,
            call_path: CallPath(Vec::new()),
            related: Vec::new(),
            reference: None,
            message: message.into(),
        }
    }

    /// The error, naming `entry`.
    pub fn with_entry(mut self, entry: EntryRef) -> LoadError {
        self.entry = Some(entry);
        self
    }

    /// The error, at `call_path`.
    pub fn with_call_path(mut self, call_path: CallPath) -> LoadError {
        self.call_path = call_path;
        self
    }

    /// The error, with `related` places.
    pub fn with_related(mut self, related: Vec<(SourceFile, CallPath)>) -> LoadError {
        self.related = related;
        self
    }

    /// The error, about the schema reference `reference`.
    pub fn with_reference(mut self, reference: SchemaReference) -> LoadError {
        self.reference = Some(reference);
        self
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.file)?;
        if let Some(entry) = &self.entry {
            write!(f, ": {entry}")?;
        }
        if !self.call_path.0.is_empty() {
            write!(f, ": at {}", self.call_path)?;
        }
        write!(f, ": {}: {}", self.code, self.message)?;
        if let Some(reference) = &self.reference {
            write!(f, ": reference {reference}")?;
        }
        for (file, path) in &self.related {
            if path.0.is_empty() {
                write!(f, "; see {file}")?;
            } else {
                write!(f, "; see {file} at {path}")?;
            }
        }
        Ok(())
    }
}

impl std::error::Error for LoadError {}

/// A load that stopped: the phase that found errors, and every error it found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadFailure {
    /// The phase that found the errors.
    pub phase: Phase,
    /// Every error it found.
    pub errors: Vec<LoadError>,
}

impl fmt::Display for LoadFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "pipeline load failed in phase {} with {} error(s)",
            self.phase,
            self.errors.len()
        )?;
        for error in &self.errors {
            write!(f, "\n- {error}")?;
        }
        Ok(())
    }
}

impl std::error::Error for LoadFailure {}

/// Loads `input` through the standard phases ([`Driver::standard`]), phases 1 to 9 and the
/// report.
pub fn load(input: LoadInput, context: &LoadContext) -> Result<Ir, LoadFailure> {
    Driver::standard().run(input, context)
}

/// Compiles `input`: loads it through the standard phases ([`load`]) and builds the
/// [`CompiledProgram`] from the IR, with the context's resolved settings and the manifest of the
/// referenced files, each hashed by its listing, or returns every error of the phase that
/// stopped the load.
pub fn compile(input: LoadInput, context: &LoadContext) -> Result<CompiledProgram, Vec<LoadError>> {
    load(input, context)
        .map(|ir| {
            let mut program = CompiledProgram::from_ir(&ir);
            program.settings = context.resolved.clone();
            program
        })
        .map_err(|failure| failure.errors)
}

/// The document set of a definitions location: the paths of `listing` under `pipelines/` that
/// end in `.yaml`, sorted.
pub fn document_set(listing: &BTreeMap<String, String>) -> Vec<String> {
    listing
        .keys()
        .filter(|path| path.starts_with("pipelines/") && path.ends_with(".yaml"))
        .cloned()
        .collect()
}
