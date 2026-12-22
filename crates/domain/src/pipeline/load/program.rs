//! The compiled program: the one checked form of a project's pipeline definitions, built from
//! the IR once every phase has passed, with its canonical bytes and their sha256.
//!
//! The program holds eight maps and two parts:
//!
//! - **`calls`:** one [`ProgramEntry`] per call path of the routing table, with each occurrence
//!   at that path: its substituted call site (bindings, `rounds`, `timeouts`, `timeout`), its
//!   reach and limit level, its resolved routing, its substituted action instance and, for
//!   `check_verdict`, its resolved mode and threshold, and, once per call list it runs in, its
//!   guards with their counters and ranks and its lifecycle state ([`ProgramPlace`]);
//! - **`frames`:** each pipeline's and each sequence call's call list, a sequence called from a
//!   chain included, with the sequence call site that expands it, its sites in order and its
//!   counters by rank, one per call site at each path;
//! - **`pipelines`:** each pipeline's trigger and state;
//! - **`actions`**, **`agents`** and **`kinds`:** every namespace definition of each category, by
//!   name, as written;
//! - **`outputs`:** the [`KindCheck`] of every output of every namespace action and of every
//!   built-in the program calls, by action and output name: a built-in kind, or a custom kind's
//!   frontmatter check, its template's sha256 and its outcome field;
//! - **`reports`:** each pipeline's [`LoadReport`];
//! - **`settings`:** the settings it reads, `pipeline.agent`, `pipeline.non_production` and the
//!   `pipeline.gates` keys, each from its home document, the repository keys per repository
//!   ([`ResolvedSettings`]);
//! - **`manifest`:** every file the merged namespace references, by the reference as the program
//!   writes it, with the origin, path and sha256 of the file that serves it ([`ProgramFile`]).
//!
//! An occurrence is one site, reach and limit level at a path, but two sequences that meet at one
//! path, a call-list row and a chain call, can hold an identical site. What the site, its called
//! action and its arguments decide (routing, the action instance, the verdict) is the same in
//! both; restart and skip targets are names that each frame resolves against its own sites. What
//! the holding call list decides, the counters behind its guards and the enclosing sequence's
//! state, is kept per call list, keyed by the frame that holds the occurrence.
//!
//! Definitions are held without the files that define them, so moving a definition between files
//! leaves the bytes unchanged. A pack-local file reference is written in full, and the manifest
//! names each referenced file's origin, path and sha256, so moving a referenced file or changing
//! its bytes changes them. The bytes are the program's JSON in the
//! canonical form ([`canonical_json`]); each list whose order comes from the walk is sorted by its
//! items' canonical bytes, so input order cannot reach them, while call-list order, chain order
//! and counter rank, which are meaning, stay as they are. A program is read back from its
//! canonical bytes only ([`CompiledProgram::from_canonical_bytes`]).

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::driver::{Defined, Ir, Target};
use super::expand::ExpandedCall;
use super::kinds::{KindResolver, ResolvedKind, data_only};
use super::report;
use super::report::LoadReport;
use super::resolve::site_name;
use super::routing::Routing;
use super::settings::Resolved;
use super::termination::{CallListLoops, Counter};
use super::walk::{self, LimitLevel, Occurrence, Reach, Slot};
use super::{EntryCategory, EntryRef};
use crate::artefact::ArtefactKind;
use crate::digest::{canonical_json, sha256_hex};
use crate::ids::RepoKey;
use crate::pipeline::action::{Action, ActionImpl, WorkState};
use crate::pipeline::agent::{Agent, CustomKind, FrontmatterDecl};
use crate::pipeline::builtins;
use crate::pipeline::call::CallSite;
use crate::pipeline::document::{PackName, SemVer};
use crate::pipeline::refs::{CallPath, FileRef};
use crate::pipeline::scalar::Name;
use crate::pipeline::trigger::Trigger;
use crate::records::Mode;

/// The compiled program of a project's pipeline definitions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct CompiledProgram {
    /// One entry per call path of the routing table.
    pub calls: BTreeMap<CallPath, ProgramEntry>,
    /// Each call list, by the call path that expands it: a pipeline's name, or a sequence call's
    /// path. A path may expand more than one call list, a call-list row and a chain call of
    /// different sequences at one path, so each path holds one frame per sequence call site,
    /// sorted by their canonical bytes.
    pub frames: BTreeMap<CallPath, Vec<ProgramFrame>>,
    /// Each pipeline's trigger and state, by name.
    pub pipelines: BTreeMap<Name, ProgramPipeline>,
    /// Every namespace action, by name, as written.
    pub actions: BTreeMap<Name, Action>,
    /// Every namespace agent, by name.
    pub agents: BTreeMap<Name, Agent>,
    /// Every namespace custom kind, by name.
    pub kinds: BTreeMap<Name, CustomKind>,
    /// The kind check of every output of every namespace action and every called built-in, by
    /// action name and output name; an action without outputs is absent.
    pub outputs: BTreeMap<Name, BTreeMap<Name, KindCheck>>,
    /// Each pipeline's load report, by name.
    pub reports: BTreeMap<Name, LoadReport>,
    /// The settings it reads, resolved from the settings and repository documents.
    pub settings: ResolvedSettings,
    /// Every file the namespace's definitions reference, by the reference as the program writes
    /// it, a pack-local reference in full.
    pub manifest: BTreeMap<String, ProgramFile>,
}

/// The full name of a data message, such as `mintswarm.runner.v1.PlanData`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[serde(transparent)]
pub struct DataMessage(pub String);

/// A lowercase hex sha256.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[serde(transparent)]
pub struct Sha256(pub String);

/// What checks a custom kind's frontmatter.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum FrontmatterCheck {
    /// No `frontmatter`: the frontmatter holds no data keys.
    Empty,
    /// `{ builtin }`: the data message of the built-in data-only kind it names.
    Builtin(DataMessage),
    /// `{ schema }`: the JSON Schema 2020-12 file whose bytes hash to this sha256, the same value
    /// as its manifest entry.
    Schema(Sha256),
}

/// What an output's artefact is checked by.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum KindCheck {
    /// A built-in kind.
    Builtin(ArtefactKind),
    /// A custom kind.
    Custom {
        /// What checks its frontmatter.
        frontmatter: FrontmatterCheck,
        /// The sha256 of its template, as the manifest gives it; `None` when it has none.
        template: Option<Sha256>,
        /// The top-level frontmatter field whose value is the action's outcome.
        outcome: Option<Name>,
    },
}

/// The settings a program reads, resolved from the project's settings and repository documents,
/// each value as written. A key the documents leave out or write as null is absent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ResolvedSettings {
    /// `pipeline.agent` of `settings.yaml`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<Value>,
    /// The keys of `pipeline.gates` homed in `settings.yaml`, by key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub gates: BTreeMap<String, Value>,
    /// The keys homed in each repository document, by repository; a repository with none is
    /// absent.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub repositories: BTreeMap<RepoKey, RepositorySettings>,
}

/// The settings a program reads from one repository document, each value as written.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct RepositorySettings {
    /// `pipeline.non_production`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub non_production: Option<Value>,
    /// The keys of `pipeline.gates` homed in the repository document, by key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub gates: BTreeMap<String, Value>,
}

impl RepositorySettings {
    /// Whether it holds no key.
    pub fn is_empty(&self) -> bool {
        self.non_production.is_none() && self.gates.is_empty()
    }
}

/// Where a referenced file is served from.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum FileOrigin {
    /// The project's definitions location.
    Project,
    /// An imported pipeline pack, at its version.
    Pack {
        /// The pack, `@<owner>/<pack>`.
        name: PackName,
        /// Its release version.
        version: SemVer,
    },
}

/// A file the program references: the origin that serves it, its path there and the sha256 of
/// its bytes.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ProgramFile {
    /// Where it is served from: the project for a local reference and for an overridden pack
    /// file, else the pack.
    pub origin: FileOrigin,
    /// Its `/`-separated path in its origin.
    pub path: String,
    /// The lowercase hex sha256 of its bytes, as its origin's listing gives it.
    pub sha256: String,
}

impl ProgramFile {
    /// The file `path` of `origin`, whose bytes hash to `sha256`.
    pub fn new(origin: FileOrigin, path: impl Into<String>, sha256: impl Into<String>) -> Self {
        ProgramFile {
            origin,
            path: path.into(),
            sha256: sha256.into(),
        }
    }
}

/// The entry of one call path: every occurrence at it, sorted by their canonical bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ProgramEntry {
    /// The occurrences, one per site, reach and limit level.
    pub occurrences: Vec<ProgramCall>,
}

/// One call occurrence at a call path.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ProgramCall {
    /// The call site, substituted: its bindings, params, `rounds`, `timeouts`, `timeout` and
    /// hooks.
    pub site: CallSite,
    /// Whether it is reached from an `exceeded` chain in its frame.
    pub reach: Reach,
    /// Where it sits relative to a trigger's limit chain.
    pub limit: LimitLevel,
    /// Its resolved routing.
    pub routing: Routing,
    /// What depends on the call list it runs in, once per such list, sorted by their canonical
    /// bytes.
    pub places: Vec<ProgramPlace>,
    /// The called action's substituted instance; `None` for a built-in.
    pub action: Option<Action>,
    /// The resolved mode and threshold of a `check_verdict` call; `None` for any other call.
    pub verdict: Option<ProgramVerdict>,
}

/// The frame an occurrence runs in: the call list that holds it, directly as a site or through a
/// chain of a site, as its path and its sequence call site.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ProgramFrameKey {
    /// The path of the frame in [`CompiledProgram::frames`].
    pub path: CallPath,
    /// The frame's [`ProgramFrame::call`]; `None` for a pipeline's call list.
    pub call: Option<CallSite>,
}

impl ProgramCall {
    /// What it holds in the frame `key`, or outside any call list for `None`; `None` when it does
    /// not run there.
    pub fn place_in(&self, key: Option<&ProgramFrameKey>) -> Option<&ProgramPlace> {
        self.places.iter().find(|place| place.frame.as_ref() == key)
    }
}

/// What an occurrence holds in one frame it runs in.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ProgramPlace {
    /// The frame; `None` for a call of a trigger's `limit.exceeded` chain, which runs in no call
    /// list.
    pub frame: Option<ProgramFrameKey>,
    /// Its guards, one per `rounds` entry with a counter of that frame, when it is a site of the
    /// frame's call list; empty for a call in a chain.
    pub guards: Vec<ProgramGuard>,
    /// Its resolved lifecycle state there: its own, else the nearest enclosing sequence's, else
    /// the pipeline's; `None` for a sequence call.
    pub state: Option<WorkState>,
}

/// A guard of a call-list site: a `rounds` entry with its counter.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ProgramGuard {
    /// The `from` call site.
    pub from: Name,
    /// The number of restarts allowed from it.
    pub max: u32,
    /// The index of its counter in its frame's counters.
    pub counter: usize,
    /// Its counter's rank, 0 the highest.
    pub rank: usize,
}

/// A `check_verdict` call's resolved arguments, each with the reference it was read through.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ProgramVerdict {
    /// The resolved mode; `None` when the site gives none.
    pub mode: Option<Resolved<Mode>>,
    /// The resolved threshold; `None` when the site gives none.
    pub threshold: Option<Resolved<u32>>,
}

/// A call list: the sequence call that expands it, its substituted sites in order, and its
/// counters by rank.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ProgramFrame {
    /// The substituted sequence call site that expands it; `None` for a pipeline's call list.
    pub call: Option<CallSite>,
    /// The sites, in order.
    pub sites: Vec<CallSite>,
    /// The counters, by rank, highest first.
    pub counters: Vec<Counter>,
}

/// A pipeline's trigger and state; its calls are in [`CompiledProgram::frames`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ProgramPipeline {
    /// What starts a run.
    pub trigger: Trigger,
    /// The state of its call sites.
    pub state: Option<WorkState>,
}

/// Why bytes are not a compiled program's canonical bytes.
#[derive(Debug)]
#[non_exhaustive]
pub enum ProgramReadError {
    /// They are no JSON of a program. A program that nests deeper than the JSON reader's limit of
    /// 128 levels is refused here too: the loader keeps the calls of definitions that load within
    /// it, but a settings value it copies can still nest that deep.
    Json(serde_json::Error),
    /// They read as a program, whose canonical bytes differ from them.
    NotCanonical,
}

impl fmt::Display for ProgramReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProgramReadError::Json(error) => {
                write!(f, "the bytes are no JSON of a compiled program: {error}")
            }
            ProgramReadError::NotCanonical => f.write_str(
                "the bytes differ from the canonical bytes of the compiled program they hold",
            ),
        }
    }
}

impl std::error::Error for ProgramReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ProgramReadError::Json(error) => Some(error),
            ProgramReadError::NotCanonical => None,
        }
    }
}

/// `path`, then `name`.
fn below(path: &CallPath, name: &Name) -> CallPath {
    let mut path = path.clone();
    path.0.push(name.clone());
    path
}

/// The canonical bytes of `value`.
fn bytes_of<T: Serialize>(value: &T) -> Vec<u8> {
    canonical_json(
        &serde_json::to_value(value)
            .expect("every program map key serialises as a string, so the value always converts"),
    )
}

/// Sorts `items` by their canonical bytes.
fn sort_canonical<T: Serialize>(items: &mut [T]) {
    items.sort_by_cached_key(bytes_of);
}

/// Whether `items` ascend strictly by their canonical bytes, as [`sort_canonical`] leaves a list
/// without repeats.
fn ascends_canonically<T: Serialize>(items: &[T]) -> bool {
    items.len() < 2 || ascends(&items.iter().map(bytes_of).collect::<Vec<_>>())
}

/// Whether `items` ascend strictly.
fn ascends<T: Ord>(items: &[T]) -> bool {
    items.is_sorted_by(|a, b| a < b)
}

/// Adds `call` and every call it holds, recursively.
fn collect_calls<'a>(call: &'a ExpandedCall, calls: &mut Vec<&'a ExpandedCall>) {
    calls.push(call);
    for held in &call.held {
        collect_calls(held, calls);
    }
}

impl CompiledProgram {
    /// The program of `ir`, which every phase has passed, with default resolved settings;
    /// [`super::compile`] sets them from its context.
    pub fn from_ir(ir: &Ir) -> CompiledProgram {
        let namespace = &ir.namespace;
        let mut expanded = Vec::new();
        for row in ir.table.rows.values() {
            collect_calls(row, &mut expanded);
        }
        for held in ir.table.held.values().flatten() {
            collect_calls(held, &mut expanded);
        }
        // Phase 3 cuts a call only in definitions that phase 6 refuses, and the substituted site
        // decides the instance, so every expanded call with one path and site holds the same
        // one, and the first match is enough.
        let instance = |path: &CallPath, site: &CallSite| {
            expanded
                .iter()
                .find(|call| call.path == *path && call.site == *site)
                .and_then(|call| call.action.clone())
        };

        let mut frames: BTreeMap<CallPath, Vec<ProgramFrame>> = BTreeMap::new();
        for (name, defined) in &namespace.pipelines {
            let path = CallPath(vec![name.clone()]);
            let holder = EntryRef::new(EntryCategory::Pipeline, name.as_str());
            let sites = defined
                .value
                .calls
                .iter()
                .map(|site| {
                    ir.table
                        .rows
                        .get(&below(&path, site_name(site)))
                        .map_or_else(|| site.clone(), |row| row.site.clone())
                })
                .collect();
            frames.insert(path, vec![frame(ir, &holder, None, sites)]);
        }
        for call in &expanded {
            if let Some(ActionImpl::Sequence { calls }) =
                call.action.as_ref().map(|action| &action.impl_)
            {
                let at = frames.entry(call.path.clone()).or_default();
                if at.iter().any(|f| f.call.as_ref() == Some(&call.site)) {
                    continue;
                }
                let holder = EntryRef::new(EntryCategory::Action, call.site.call.as_str());
                at.push(frame(ir, &holder, Some(call.site.clone()), calls.clone()));
            }
        }
        for at in frames.values_mut() {
            sort_canonical(at);
        }
        let found = walk::occurrences(ir);
        type Places<'a> = Vec<(&'a CallSite, Reach, LimitLevel, Vec<ProgramPlace>)>;
        let mut places: BTreeMap<&CallPath, Places<'_>> = BTreeMap::new();
        for (index, o) in found.iter().enumerate() {
            let frame = frame_key(&found, index);
            let guards = match (&o.slot, &frame) {
                (Slot::CallList, Some(key)) => frame_holder(key)
                    .and_then(|holder| ir.loops.get(&holder))
                    .map(|loops| guards(loops, o.site))
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            let place = ProgramPlace {
                frame,
                guards,
                state: report::resolve(o).state(),
            };
            let at = places.entry(&o.path).or_default();
            let entry = at
                .iter()
                .position(|(site, reach, limit, _)| {
                    *site == o.site && *reach == o.reach && *limit == o.limit
                })
                .unwrap_or_else(|| {
                    at.push((o.site, o.reach, o.limit, Vec::new()));
                    at.len() - 1
                });
            if !at[entry].3.contains(&place) {
                at[entry].3.push(place);
            }
        }

        let mut calls = BTreeMap::new();
        for (path, routed) in &ir.routing.calls {
            let mut occurrences: Vec<ProgramCall> = routed
                .iter()
                .map(|call| {
                    let mut places: Vec<ProgramPlace> = places
                        .get(path)
                        .into_iter()
                        .flatten()
                        .find(|(site, reach, limit, _)| {
                            **site == call.site && *reach == call.reach && *limit == call.limit
                        })
                        .map(|(_, _, _, places)| places.clone())
                        .unwrap_or_default();
                    sort_canonical(&mut places);
                    let verdict = ir
                        .verdicts
                        .iter()
                        .find(|verdict| verdict.path == *path && verdict.site == call.site)
                        .map(|verdict| ProgramVerdict {
                            mode: verdict.mode.clone(),
                            threshold: verdict.threshold.clone(),
                        });
                    ProgramCall {
                        site: call.site.clone(),
                        reach: call.reach,
                        limit: call.limit,
                        routing: call.routing.clone(),
                        places,
                        action: instance(path, &call.site),
                        verdict,
                    }
                })
                .collect();
            sort_canonical(&mut occurrences);
            calls.insert(path.clone(), ProgramEntry { occurrences });
        }

        let pipelines = namespace
            .pipelines
            .iter()
            .map(|(name, defined)| {
                let pipeline = ProgramPipeline {
                    trigger: defined.value.trigger.clone(),
                    state: defined.value.state,
                };
                (name.clone(), pipeline)
            })
            .collect();
        let reports = ir
            .reports
            .iter()
            .map(|(name, report)| {
                let mut report = report.clone();
                sort_canonical(&mut report.states);
                sort_canonical(&mut report.dangerously_auto);
                (name.clone(), report)
            })
            .collect();
        CompiledProgram {
            calls,
            frames,
            pipelines,
            actions: values(&namespace.actions),
            agents: values(&namespace.agents),
            kinds: values(&namespace.kinds),
            outputs: kind_checks(ir),
            reports,
            settings: ResolvedSettings::default(),
            manifest: ir.files.clone(),
        }
    }

    /// The program's canonical bytes: its JSON with every object's keys sorted and no
    /// whitespace.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        bytes_of(self)
    }

    /// Reads a program from its canonical bytes, the inverse of
    /// [`CompiledProgram::canonical_bytes`]. Bytes in any other form of the same program, such as
    /// with another spacing, an unknown key, or a sorted list in another order or with a repeated
    /// item, are refused, and so is a program that nests deeper than the JSON reader's limit of 128
    /// levels, which the calls of definitions that load never do.
    pub fn from_canonical_bytes(bytes: &[u8]) -> Result<CompiledProgram, ProgramReadError> {
        let program: CompiledProgram =
            serde_json::from_slice(bytes).map_err(ProgramReadError::Json)?;
        if program.canonical_bytes() == bytes && program.lists_ascend() {
            Ok(program)
        } else {
            Err(ProgramReadError::NotCanonical)
        }
    }

    /// Whether every list that [`CompiledProgram::from_ir`] writes in an order of its own stands in
    /// that order. No such list holds an item twice: each is built without repeats, the frames of
    /// a path one per call site, and its occurrences one per site, reach and limit level.
    fn lists_ascend(&self) -> bool {
        let frames = self.frames.values().all(|at| {
            let ranked = |frame: &ProgramFrame| {
                let mut counters = frame.counters.iter().enumerate();
                counters.all(|(index, counter)| counter.rank == index)
            };
            ascends_canonically(at) && at.iter().all(ranked)
        });
        let calls = self.calls.values().all(|entry| {
            let mut occurrences = entry.occurrences.iter();
            ascends_canonically(&entry.occurrences)
                && occurrences.all(|call| ascends_canonically(&call.places))
        });
        let reports = self.reports.values().all(|report| {
            ascends_canonically(&report.states)
                && ascends_canonically(&report.dangerously_auto)
                && report
                    .left_out
                    .is_sorted_by(|a, b| a.safeguard < b.safeguard)
                && report.left_out.iter().all(|left| ascends(&left.reached))
        });
        frames && calls && reports
    }

    /// The key of the call list of the pipeline `pipeline`, a run's root frame; `None` when the
    /// program has no such pipeline. Every other frame's key comes from the call that expands it
    /// ([`PlacedCall::expands`](super::PlacedCall::expands)).
    pub fn root_frame(&self, pipeline: &Name) -> Option<ProgramFrameKey> {
        let key = ProgramFrameKey {
            path: CallPath(vec![pipeline.clone()]),
            call: None,
        };
        self.frame(&key).is_some().then_some(key)
    }

    /// The call list `key` names: one path may expand several.
    pub fn frame(&self, key: &ProgramFrameKey) -> Option<&ProgramFrame> {
        self.frames
            .get(&key.path)?
            .iter()
            .find(|frame| frame.call == key.call)
    }

    /// The occurrence at `path` of the substituted call site `site`, with its reach and limit
    /// level. What depends on the frame is in its [`ProgramCall::place_in`].
    pub fn occurrence(
        &self,
        path: &CallPath,
        site: &CallSite,
        reach: Reach,
        limit: LimitLevel,
    ) -> Option<&ProgramCall> {
        self.calls
            .get(path)?
            .occurrences
            .iter()
            .find(|call| call.site == *site && call.reach == reach && call.limit == limit)
    }

    /// The sha256 of [`CompiledProgram::canonical_bytes`], in lowercase hex.
    pub fn sha256(&self) -> String {
        sha256_hex(&self.canonical_bytes())
    }
}

/// The kind check of every output of every namespace action and of every built-in `ir` calls,
/// by action and output name, leaving out actions without outputs.
fn kind_checks(ir: &Ir) -> BTreeMap<Name, BTreeMap<Name, KindCheck>> {
    let kinds = KindResolver::new(&ir.namespace);
    let mut outputs = BTreeMap::new();
    for (name, defined) in &ir.namespace.actions {
        let checks: BTreeMap<Name, KindCheck> = defined
            .value
            .outputs
            .iter()
            .filter_map(|(output, decl)| {
                Some((output.clone(), kind_check(ir, &kinds, &decl.kind)?))
            })
            .collect();
        if !checks.is_empty() {
            outputs.insert(name.clone(), checks);
        }
    }
    for call in ir
        .calls
        .iter()
        .filter(|call| call.target == Target::Builtin)
    {
        let Some(signature) = builtins::signature(call.call.as_str()) else {
            continue;
        };
        let checks: BTreeMap<Name, KindCheck> = signature
            .outputs
            .iter()
            .filter_map(|output| {
                Some((
                    Name::parse(output.name).ok()?,
                    KindCheck::Builtin(output.kind),
                ))
            })
            .collect();
        if !checks.is_empty() {
            outputs.insert(call.call.clone(), checks);
        }
    }
    outputs
}

/// The kind check of the kind `name`; `None` for a provided kind and a name that names no kind,
/// which phase 4 refuses.
fn kind_check(ir: &Ir, kinds: &KindResolver, name: &Name) -> Option<KindCheck> {
    match kinds.resolve(name.as_str())? {
        ResolvedKind::Builtin(kind) => Some(KindCheck::Builtin(kind)),
        ResolvedKind::Custom(_) => {
            let kind = &ir.namespace.kinds.get(name)?.value;
            let sha256 = |reference: &FileRef| {
                ir.files
                    .get(&reference.to_string())
                    .map(|file| Sha256(file.sha256.clone()))
            };
            let frontmatter = match &kind.frontmatter {
                None => FrontmatterCheck::Empty,
                Some(FrontmatterDecl::Builtin(builtin)) => {
                    let message = data_only(builtin.as_str())?.data_message()?;
                    FrontmatterCheck::Builtin(DataMessage(message.to_owned()))
                }
                Some(FrontmatterDecl::Schema(schema)) => FrontmatterCheck::Schema(sha256(schema)?),
            };
            Some(KindCheck::Custom {
                frontmatter,
                template: kind.template.as_ref().and_then(sha256),
                outcome: kind.outcome.clone(),
            })
        }
        ResolvedKind::Provided => None,
    }
}

/// The values of `map`, by name, without their files.
fn values<T: Clone>(map: &BTreeMap<Name, Defined<T>>) -> BTreeMap<Name, T> {
    map.iter()
        .map(|(name, defined)| (name.clone(), defined.value.clone()))
        .collect()
}

/// The guards of the call-list site `site`, read from the loops of the call list that holds it.
fn guards(loops: &CallListLoops, site: &CallSite) -> Vec<ProgramGuard> {
    site.rounds
        .iter()
        .filter_map(|rounds| {
            let counter = loops.counter(site_name(site), &rounds.from)?;
            Some(ProgramGuard {
                from: rounds.from.clone(),
                max: rounds.max,
                counter,
                rank: loops.counters[counter].rank,
            })
        })
        .collect()
}

/// The pipeline or sequence action whose call list the frame `key` is.
fn frame_holder(key: &ProgramFrameKey) -> Option<EntryRef> {
    Some(match &key.call {
        Some(call) => EntryRef::new(EntryCategory::Action, call.call.as_str()),
        None => EntryRef::new(EntryCategory::Pipeline, key.path.0.first()?.as_str()),
    })
}

/// The frame the walk's occurrence at `index` runs in: the call list that holds it, or that holds
/// the nearest occurrence above it in a call list; `None` below a trigger's limit chain only.
fn frame_key(found: &[Occurrence<'_>], index: usize) -> Option<ProgramFrameKey> {
    let o = &found[index];
    match o.slot {
        Slot::CallList => {
            let (_, parent) = o.path.0.split_last()?;
            Some(ProgramFrameKey {
                path: CallPath(parent.to_vec()),
                call: o.holder.map(|holder| found[holder].site.clone()),
            })
        }
        _ => frame_key(found, o.holder?),
    }
}

/// The frame of the call list `holder` holds, expanded by `call`, with `sites`.
fn frame(ir: &Ir, holder: &EntryRef, call: Option<CallSite>, sites: Vec<CallSite>) -> ProgramFrame {
    ProgramFrame {
        call,
        sites,
        counters: ir
            .loops
            .get(holder)
            .map(|loops| loops.counters.clone())
            .unwrap_or_default(),
    }
}
