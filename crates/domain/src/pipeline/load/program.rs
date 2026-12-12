//! The compiled program: the one checked form of a project's pipeline definitions, built from
//! the IR once every phase has passed, with its canonical bytes and their sha256.
//!
//! The program holds seven maps:
//!
//! - **`calls`:** one [`ProgramEntry`] per call path of the routing table, with each occurrence
//!   at that path: its substituted call site (bindings, `rounds`, `timeouts`, `timeout`), its
//!   reach and limit level, its resolved routing, its guards with their counters and ranks, its
//!   lifecycle state, its substituted action instance and, for `check_verdict`, its resolved mode
//!   and threshold;
//! - **`frames`:** each pipeline's and each sequence call's call list, its sites in order and its
//!   counters by rank;
//! - **`pipelines`:** each pipeline's trigger and state;
//! - **`actions`**, **`agents`** and **`kinds`:** every namespace definition of each category, by
//!   name, as written;
//! - **`reports`:** each pipeline's [`LoadReport`].
//!
//! Source file paths, pack origins and the imports that resolved them stay out, so moving a
//! definition between files leaves the bytes unchanged. The bytes are the program's JSON in the
//! canonical form ([`canonical_json`]); each list whose order comes from the walk is sorted by its
//! items' canonical bytes, so input order cannot reach them, while call-list order, chain order
//! and counter rank, which are meaning, stay as they are.

use std::collections::BTreeMap;

use serde::Serialize;

use super::driver::{Defined, Ir};
use super::expand::ExpandedCall;
use super::report::LoadReport;
use super::resolve::site_name;
use super::routing::Routing;
use super::settings::Resolved;
use super::termination::Counter;
use super::walk::{LimitLevel, Reach};
use super::{EntryCategory, EntryRef};
use crate::digest::{canonical_json, sha256_hex};
use crate::pipeline::action::{Action, ActionImpl, WorkState};
use crate::pipeline::agent::{Agent, CustomKind};
use crate::pipeline::call::CallSite;
use crate::pipeline::refs::CallPath;
use crate::pipeline::scalar::Name;
use crate::pipeline::trigger::Trigger;
use crate::records::Mode;

/// The compiled program of a project's pipeline definitions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CompiledProgram {
    /// One entry per call path of the routing table.
    pub calls: BTreeMap<CallPath, ProgramEntry>,
    /// Each call list, by the call path that expands it: a pipeline's name, or a sequence call's
    /// path.
    pub frames: BTreeMap<CallPath, ProgramFrame>,
    /// Each pipeline's trigger and state, by name.
    pub pipelines: BTreeMap<Name, ProgramPipeline>,
    /// Every namespace action, by name, as written.
    pub actions: BTreeMap<Name, Action>,
    /// Every namespace agent, by name.
    pub agents: BTreeMap<Name, Agent>,
    /// Every namespace custom kind, by name.
    pub kinds: BTreeMap<Name, CustomKind>,
    /// Each pipeline's load report, by name.
    pub reports: BTreeMap<Name, LoadReport>,
}

/// The entry of one call path: every occurrence at it, sorted by their canonical bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ProgramEntry {
    /// The occurrences, one per site, reach and limit level.
    pub occurrences: Vec<ProgramCall>,
}

/// One call occurrence at a call path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
    /// Its guards, one per `rounds` entry with a counter; empty outside a call list.
    pub guards: Vec<ProgramGuard>,
    /// Its resolved lifecycle state; `None` for a sequence call.
    pub state: Option<WorkState>,
    /// The called action's substituted instance; `None` for a built-in and for a cut call.
    pub action: Option<Action>,
    /// The resolved mode and threshold of a `check_verdict` call; `None` for any other call.
    pub verdict: Option<ProgramVerdict>,
}

/// A guard of a call-list site: a `rounds` entry with its counter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ProgramVerdict {
    /// The resolved mode; `None` when the site gives none.
    pub mode: Option<Resolved<Mode>>,
    /// The resolved threshold; `None` when the site gives none.
    pub threshold: Option<Resolved<u32>>,
}

/// A call list: its substituted sites in order, and its counters by rank.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ProgramFrame {
    /// The sites, in order.
    pub sites: Vec<CallSite>,
    /// The counters, by rank, highest first.
    pub counters: Vec<Counter>,
}

/// A pipeline's trigger and state; its calls are in [`CompiledProgram::frames`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ProgramPipeline {
    /// What starts a run.
    pub trigger: Trigger,
    /// The state of its call sites.
    pub state: Option<WorkState>,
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

/// Adds the action instance of `call` and of every call it holds, at their paths and sites.
fn collect_actions<'a>(
    call: &'a ExpandedCall,
    actions: &mut Vec<(&'a CallPath, &'a CallSite, &'a Action)>,
) {
    if let Some(action) = &call.action {
        actions.push((&call.path, &call.site, action));
    }
    for held in &call.held {
        collect_actions(held, actions);
    }
}

impl CompiledProgram {
    /// The program of `ir`, which every phase has passed.
    pub fn from_ir(ir: &Ir) -> CompiledProgram {
        let namespace = &ir.namespace;
        let mut instances = Vec::new();
        for row in ir.table.rows.values() {
            collect_actions(row, &mut instances);
        }
        for held in ir.table.held.values().flatten() {
            collect_actions(held, &mut instances);
        }
        let instance = |path: &CallPath, site: &CallSite| {
            instances
                .iter()
                .find(|(p, s, _)| *p == path && *s == site)
                .map(|(_, _, action)| (*action).clone())
        };

        let mut calls = BTreeMap::new();
        for (path, routed) in &ir.routing.calls {
            let row = ir.table.rows.get(path);
            let mut occurrences: Vec<ProgramCall> = routed
                .iter()
                .map(|call| {
                    let in_list = row.filter(|row| row.site == call.site);
                    let guards = in_list.map(|row| guards(ir, row)).unwrap_or_default();
                    let state = path.0.first().and_then(|pipeline| {
                        ir.reports.get(pipeline)?.states.iter().find_map(|stated| {
                            (stated.path == *path
                                && stated.site == call.site
                                && stated.reach == call.reach
                                && stated.limit == call.limit)
                                .then_some(stated.state)
                        })
                    });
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
                        guards,
                        state,
                        action: instance(path, &call.site),
                        verdict,
                    }
                })
                .collect();
            sort_canonical(&mut occurrences);
            calls.insert(path.clone(), ProgramEntry { occurrences });
        }

        let mut frames = BTreeMap::new();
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
            frames.insert(path, frame(ir, &holder, sites));
        }
        for (path, row) in &ir.table.rows {
            if let Some(ActionImpl::Sequence { calls }) =
                row.action.as_ref().map(|action| &action.impl_)
            {
                let holder = EntryRef::new(EntryCategory::Action, row.site.call.as_str());
                frames.insert(path.clone(), frame(ir, &holder, calls.clone()));
            }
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
            reports,
        }
    }

    /// The program's canonical bytes: its JSON with every object's keys sorted and no
    /// whitespace.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        bytes_of(self)
    }

    /// The sha256 of [`CompiledProgram::canonical_bytes`], in lowercase hex.
    pub fn sha256(&self) -> String {
        sha256_hex(&self.canonical_bytes())
    }
}

/// The values of `map`, by name, without their files.
fn values<T: Clone>(map: &BTreeMap<Name, Defined<T>>) -> BTreeMap<Name, T> {
    map.iter()
        .map(|(name, defined)| (name.clone(), defined.value.clone()))
        .collect()
}

/// The guards of the call-list row `row`, read from its holder's loops.
fn guards(ir: &Ir, row: &ExpandedCall) -> Vec<ProgramGuard> {
    let Some(loops) = ir.loops.get(&row.entry) else {
        return Vec::new();
    };
    row.site
        .rounds
        .iter()
        .filter_map(|rounds| {
            let counter = loops.counter(site_name(&row.site), &rounds.from)?;
            Some(ProgramGuard {
                from: rounds.from.clone(),
                max: rounds.max,
                counter,
                rank: loops.counters[counter].rank,
            })
        })
        .collect()
}

/// The frame of the call list `holder` holds, with `sites`.
fn frame(ir: &Ir, holder: &EntryRef, sites: Vec<CallSite>) -> ProgramFrame {
    ProgramFrame {
        sites,
        counters: ir
            .loops
            .get(holder)
            .map(|loops| loops.counters.clone())
            .unwrap_or_default(),
    }
}
