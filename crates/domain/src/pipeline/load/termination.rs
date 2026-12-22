//! Phase 6: termination. Every call list's loop counters are ranked into the loop table
//! ([`LoopTable`]), every written chain is checked once per definition, and the invocation graph
//! is checked for cycles.
//!
//! The definition pass walks every pipeline's and sequence action's call list with phase 5's
//! roots: a chain written on the call site at index `i` has its root at `i`, a `rounds` entry's
//! `exceeded` chain has its root at its `from`, and the chains of a call site written in a chain
//! inherit its root. Phase 5 has refused positional controls in actions' own chains, so these
//! chains hold every backward transfer. Counters come from the `rounds` entries of call-list
//! sites, keyed by (guarded call, `from`), and are ranked: a counter whose guarded call comes
//! earlier ranks higher, and of two on one guarded call, the one whose `from` comes later. It
//! refuses:
//!
//! - a `restart` whose target has no `rounds` entry `from` the chain's root, in an outcome,
//!   `on_status`, hook, timeout or `exceeded` chain (`unguarded_transfer`); such a transfer
//!   consumes no counter, so its chain gets no rank check;
//! - a `reset` naming no counter of the call list (`unknown_counter`);
//! - a `reset` of a counter ranked equal to or above the counter its chain's `restart` consumes
//!   (`reset_rank`). A strict total order admits no cycle, so this check is the reset graph's
//!   refusal;
//! - a cycle in the graph of `exceeded` transfers, whose edge runs from a counter to the counter
//!   consumed by a guarded `restart` written in its `exceeded` chain, at any depth
//!   (`exceeded_reentry`): a self-edge restarts the guarded call from its own `exceeded` chain,
//!   and a longer cycle is a ring of `exceeded` chains that never ends without a person.
//!
//! The invocation graph has a node per namespace action and an edge for every call site an
//! action holds, in its call list and in its hooks, outcome, status, timeout, rewind and
//! `exceeded` chains; for every literal action name given to a namespace action's `type: action`
//! parameter or to a built-in's action parameter; and, for a `$param.<name>` given to a built-in's
//! action parameter, for every literal that can reach that parameter through call sites, followed
//! to a fixed point. Each cycle is refused once (`invocation_cycle`), naming every call path on it
//! from its first action.
//!
//! Findings of the definition pass fold as phase 5's do, kept while the phase's text has room;
//! the paths a cycle's error lists stop there too.
//!
//! What can multiply pays from the load's budget before it is kept: each guarded `restart`, a
//! step and the size of its path, and as much again when it is also an edge between `exceeded`
//! chains; each pass of the fixed point that carries literal names through parameters, the bytes
//! of the names it passes on; and each name that reaches a built-in's action parameter through a
//! parameter, a step. Past the budget the phase gives one `expansion_too_large`, at the call whose
//! chain holds the `restart`, or naming the action.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::driver::{Ir, Namespace};
use super::graph;
use super::limits::{Budget, Findings, Refusal, STEP, Work, refusal_errors, size};
use super::resolve::{site_name, visit_sites};
use super::typecheck::{Finding, fold};
use super::{EntryCategory, EntryRef, LoadContext, LoadError, LoadErrorCode, SourceFile};
use crate::pipeline::action::{ActionImpl, ParamDecl};
use crate::pipeline::builtins::{self, ParamType};
use crate::pipeline::call::{CallSite, Chain, ChainEntry};
use crate::pipeline::document::Pipeline;
use crate::pipeline::refs::{CallPath, ParamArg, ParamValue};
use crate::pipeline::scalar::Name;

/// A loop counter of a call list: the guarded call, the `from` call site, the bound and the
/// rank.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct Counter {
    /// The guarded call: the call site whose `rounds` entry defines the counter.
    pub guarded: Name,
    /// The call site whose backward transfers the counter bounds.
    pub from: Name,
    /// The number of transfers allowed.
    pub max: u32,
    /// Its rank, 0 the highest; equal to its index in [`CallListLoops::counters`].
    pub rank: usize,
}

/// A guarded backward transfer written in a chain of a call list.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Transfer {
    /// The definition call path of the chain's owner.
    pub path: CallPath,
    /// The `restart` target.
    pub target: Name,
    /// The chain's root.
    pub root: Name,
    /// The index of the counter it consumes.
    pub consumed: usize,
    /// The indices of the counters its chain resets.
    pub resets: Vec<usize>,
}

/// The loops of one call list: its counters, highest rank first, and its guarded transfers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CallListLoops {
    /// The counters, by rank, highest first.
    pub counters: Vec<Counter>,
    /// The guarded backward transfers, in the order they are written.
    pub transfers: Vec<Transfer>,
}

impl CallListLoops {
    /// The index of the counter keyed by (`guarded`, `from`).
    pub fn counter(&self, guarded: &Name, from: &Name) -> Option<usize> {
        self.counters
            .iter()
            .position(|counter| counter.guarded == *guarded && counter.from == *from)
    }
}

/// The loop table: the loops of every call list, by the pipeline or sequence action that holds
/// it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct LoopTable {
    /// The loops of each call list, by holder.
    pub lists: BTreeMap<EntryRef, CallListLoops>,
}

impl LoopTable {
    /// The loops of the call list `holder` holds.
    pub fn get(&self, holder: &EntryRef) -> Option<&CallListLoops> {
        self.lists.get(holder)
    }
}

/// Phase 6: fills `ir.loops`, and returns every error the termination checks find.
pub(super) fn termination(ir: &mut Ir, _: &LoadContext) -> Vec<LoadError> {
    let namespace = &ir.namespace;
    let mut pass = Pass {
        findings: Vec::new(),
        cycles: Vec::new(),
        budget: std::mem::take(&mut ir.budget),
        cap: std::mem::take(&mut ir.findings),
        limit: None,
    };
    let mut table = LoopTable::default();
    for (name, defined) in &namespace.pipelines {
        let entry = EntryRef::new(EntryCategory::Pipeline, name.as_str());
        let loops = pass.call_list(&defined.file, &entry, name, &defined.value.calls);
        table.lists.insert(entry, loops);
    }
    for (name, defined) in &namespace.actions {
        if let ActionImpl::Sequence { calls } = &defined.value.impl_ {
            let entry = EntryRef::new(EntryCategory::Action, name.as_str());
            let loops = pass.call_list(&defined.file, &entry, name, calls);
            table.lists.insert(entry, loops);
        }
    }
    let cycles = if pass.budget.is_spent() {
        Err(pass.limit.take().map(Box::new))
    } else {
        invocation_cycles(namespace, &mut pass.budget, &mut pass.cap)
    };
    let Pass {
        findings,
        cycles: reentries,
        budget,
        cap,
        ..
    } = pass;
    ir.budget = budget;
    ir.findings = cap;
    let cycles = match cycles {
        Ok(cycles) => cycles,
        Err(limit) => return refusal_errors(limit),
    };
    ir.loops = table;
    let mut errors = fold(findings);
    errors.extend(reentries);
    errors.extend(cycles);
    errors
}

/// The counters of `calls`, ranked: by guarded position ascending, then by `from` position
/// descending. A `rounds` entry whose `from` names no call site, or that repeats a key, adds
/// none.
fn counters(calls: &[CallSite]) -> Vec<Counter> {
    let mut found: Vec<(usize, usize, Counter)> = Vec::new();
    for (guarded_at, site) in calls.iter().enumerate() {
        for rounds in &site.rounds {
            let Some(from_at) = position(calls, &rounds.from) else {
                continue;
            };
            let guarded = site_name(site).clone();
            let known = found
                .iter()
                .any(|(_, _, c)| c.guarded == guarded && c.from == rounds.from);
            if !known {
                found.push((
                    guarded_at,
                    from_at,
                    Counter {
                        guarded,
                        from: rounds.from.clone(),
                        max: rounds.max,
                        rank: 0,
                    },
                ));
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    found
        .into_iter()
        .enumerate()
        .map(|(rank, (_, _, counter))| Counter { rank, ..counter })
        .collect()
}

/// The index in `list` of the call site named `name`.
fn position(list: &[CallSite], name: &Name) -> Option<usize> {
    list.iter().position(|site| site_name(site) == name)
}

/// `path`, then `name`.
fn below(path: &CallPath, name: &Name) -> CallPath {
    let mut path = path.clone();
    path.0.push(name.clone());
    path
}

/// `(guarded, from)`, as a message names a counter.
fn named(counter: &Counter) -> String {
    format!("`({}, {})`", counter.guarded, counter.from)
}

/// Where a chain is written: its file, entry and owner's definition path, its root's index in
/// the call list, and the counter whose `exceeded` chain holds it, if any.
#[derive(Debug, Clone)]
struct Scope<'a> {
    file: &'a SourceFile,
    entry: &'a EntryRef,
    path: CallPath,
    root: usize,
    exceeded: Option<usize>,
}

/// One call list being checked: its sites, counters, the transfers found and the `exceeded`
/// transfer edges, each a counter's outgoing edges with their definition paths.
struct List<'a> {
    calls: &'a [CallSite],
    loops: CallListLoops,
    edges: BTreeMap<usize, Vec<(CallPath, usize)>>,
}

/// The definition pass: its findings, the `exceeded_reentry` errors, what the load has spent and
/// the text of the findings kept.
struct Pass {
    findings: Vec<Finding>,
    cycles: Vec<LoadError>,
    budget: Budget,
    cap: Findings,
    /// The `expansion_too_large` of the `restart` whose payment did not fit.
    limit: Option<LoadError>,
}

impl Pass {
    /// Adds a finding at `scope`, folding on its place and `detail`.
    fn written(&mut self, scope: &Scope<'_>, code: LoadErrorCode, detail: &str, message: String) {
        let path: usize = scope.path.0.iter().map(|n| n.as_str().len() + 1).sum();
        if !self.cap.room(message.len() + path) {
            return;
        }
        self.findings.push(Finding {
            code,
            key: vec![
                scope.file.to_string(),
                scope.entry.to_string(),
                scope.path.to_string(),
                detail.to_owned(),
            ],
            file: scope.file.clone(),
            entry: scope.entry.clone(),
            path: scope.path.clone(),
            message,
            bound: None,
        });
    }

    /// Checks the chains of `calls`, held by `entry` named `holder`, and returns its loops.
    fn call_list(
        &mut self,
        file: &SourceFile,
        entry: &EntryRef,
        holder: &Name,
        calls: &[CallSite],
    ) -> CallListLoops {
        let root = CallPath(vec![holder.clone()]);
        let mut list = List {
            calls,
            loops: CallListLoops {
                counters: counters(calls),
                transfers: Vec::new(),
            },
            edges: BTreeMap::new(),
        };
        for (index, site) in calls.iter().enumerate() {
            let scope = Scope {
                file,
                entry,
                path: below(&root, site_name(site)),
                root: index,
                exceeded: None,
            };
            self.site(&mut list, &scope, site, true);
        }
        self.reentry(&list, file, entry, &root);
        list.loops
    }

    /// Checks the chains of `site`, whose own scope is `scope`; `listed` when it is a site of the
    /// call list itself, whose `rounds` entries define counters.
    fn site(&mut self, list: &mut List<'_>, scope: &Scope<'_>, site: &CallSite, listed: bool) {
        let ordinary = site
            .outcome
            .values()
            .chain(site.on_status.values())
            .chain(site.timeouts.iter().map(|step| &step.then))
            .chain([&site.before, &site.after]);
        for chain in ordinary {
            self.chain(list, scope, chain);
        }
        for rounds in &site.rounds {
            let Some(root) = position(list.calls, &rounds.from) else {
                continue;
            };
            let exceeded = if listed {
                list.loops.counter(site_name(site), &rounds.from)
            } else {
                scope.exceeded
            };
            let inner = Scope {
                root,
                exceeded,
                ..scope.clone()
            };
            self.chain(list, &inner, &rounds.exceeded);
        }
    }

    /// Checks `chain`, written at `scope`.
    fn chain(&mut self, list: &mut List<'_>, scope: &Scope<'_>, chain: &Chain) {
        let mut resets: Vec<usize> = Vec::new();
        for entry in &chain.0 {
            match entry {
                ChainEntry::Call(site) => {
                    let inner = Scope {
                        path: below(&scope.path, site_name(site)),
                        ..scope.clone()
                    };
                    self.site(list, &inner, site, false);
                }
                ChainEntry::Reset(reset) => match list.loops.counter(&reset.call, &reset.rounds) {
                    Some(counter) => resets.push(counter),
                    None => self.written(
                        scope,
                        LoadErrorCode::UnknownCounter,
                        &format!("reset {} {}", reset.call, reset.rounds),
                        format!(
                            "the `reset` names the counter `({}, {})`, but `{}` has no `rounds` \
                             entry `from: {}`",
                            reset.call, reset.rounds, reset.call, reset.rounds
                        ),
                    ),
                },
                ChainEntry::Restart(target) => self.restart(list, scope, target, &resets),
                _ => {}
            }
        }
    }

    /// Checks the `restart: target` of a chain at `scope` that resets `resets`, and records it
    /// when it is guarded.
    fn restart(&mut self, list: &mut List<'_>, scope: &Scope<'_>, target: &Name, resets: &[usize]) {
        if self.budget.is_spent() {
            return;
        }
        let Some(root_site) = list.calls.get(scope.root) else {
            return;
        };
        let root = site_name(root_site).clone();
        let Some(consumed) = list.loops.counter(target, &root) else {
            self.written(
                scope,
                LoadErrorCode::UnguardedTransfer,
                &format!("restart {target}"),
                format!(
                    "`restart: {target}` is a backward transfer from `{root}` with no guard; \
                     `{target}` needs a `rounds` entry `from: {root}`"
                ),
            );
            return;
        };
        let counters = &list.loops.counters;
        for &reset in resets {
            if reset <= consumed {
                let lowered = &counters[reset];
                self.written(
                    scope,
                    LoadErrorCode::ResetRank,
                    &format!("reset {} {}", lowered.guarded, lowered.from),
                    format!(
                        "the `reset` of {} lowers a counter ranked equal to or above {}, which \
                         this chain's `restart: {target}` consumes; a reset may only lower a \
                         counter ranked strictly below it",
                        named(lowered),
                        named(&counters[consumed])
                    ),
                );
            }
        }
        let kept = STEP.saturating_add(size(&scope.path));
        let price = if scope.exceeded.is_some() {
            kept.saturating_mul(2)
        } else {
            kept
        };
        if !self.budget.spend(price) {
            self.limit = self.budget.refusal(
                Work::FollowingNames,
                scope.file,
                Some(scope.entry),
                &scope.path,
            );
            return;
        }
        if let Some(from) = scope.exceeded {
            list.edges
                .entry(from)
                .or_default()
                .push((scope.path.clone(), consumed));
        }
        list.loops.transfers.push(Transfer {
            path: scope.path.clone(),
            target: target.clone(),
            root,
            consumed,
            resets: resets.to_vec(),
        });
    }

    /// Refuses each cycle of `exceeded` transfers of `list`, held by `entry` at `root`.
    fn reentry(&mut self, list: &List<'_>, file: &SourceFile, entry: &EntryRef, root: &CallPath) {
        let counters = &list.loops.counters;
        let edges = |counter: &usize| list.edges.get(counter).cloned().unwrap_or_default();
        for cycle in graph::cycles(0..counters.len(), edges) {
            if self.cap.is_full() {
                break;
            }
            let first = &counters[cycle[0].0];
            let mut related: Vec<(SourceFile, CallPath)> = Vec::new();
            let mut at: Vec<String> = Vec::new();
            for (_, path) in &cycle {
                let text = path.to_string();
                if !self.cap.room(2 * text.len()) {
                    at.push(format!("{} more", cycle.len() - related.len()));
                    break;
                }
                related.push((file.clone(), path.clone()));
                at.push(text);
            }
            let message = if cycle.len() == 1 {
                format!(
                    "the `exceeded` chain of {} restarts `{}` again at {}, re-entering its own \
                     loop; only a person's `do_step` may run the guarded call once more",
                    named(first),
                    first.guarded,
                    at.join(", ")
                )
            } else {
                let ring: Vec<String> = cycle
                    .iter()
                    .map(|(counter, _)| named(&counters[*counter]))
                    .collect();
                format!(
                    "the `exceeded` chains of {} restart one another's guarded calls at {}, a \
                     ring that never ends without a person",
                    ring.join(", "),
                    at.join(", ")
                )
            };
            self.cap.push(
                &mut self.cycles,
                LoadError::new(LoadErrorCode::ExceededReentry, file.clone(), message)
                    .with_entry(entry.clone())
                    .with_call_path(below(root, &first.guarded))
                    .with_related(related),
            );
        }
    }
}

/// An edge of the invocation graph: the call path of the call site that makes it, from its
/// action, and the action-valued parameter it goes through, if any.
#[derive(Debug, Clone)]
struct Hop {
    path: CallPath,
    param: Option<Name>,
}

/// Where a value given to `(action, param)` comes from.
enum Source {
    /// A literal action name.
    Literal(String),
    /// The value of a parameter of the giving site's holder.
    Param(Name, Name),
}

/// The literal action names that can reach each `(action, param)` of the namespace, given
/// directly at a call site or passed on through `$param.<name>`, followed to a fixed point. Each
/// pass pays the bytes of the names it passes on; `Err` with the one `expansion_too_large`, naming
/// the action they are passed to, once the budget is spent.
fn literal_reach(
    namespace: &Namespace,
    budget: &mut Budget,
) -> Result<BTreeMap<(Name, Name), BTreeSet<String>>, Refusal> {
    let mut gives: Vec<((Name, Name), Source)> = Vec::new();
    let mut give = |holder: Option<&Name>, site: &CallSite| {
        if !namespace.actions.contains_key(&site.call) {
            return;
        }
        for (param, value) in &site.params {
            let key = (site.call.clone(), param.clone());
            match (value, holder) {
                (ParamArg::Text(ParamValue::Value(text)), _) => {
                    gives.push((key, Source::Literal(text.clone())));
                }
                (ParamArg::Text(ParamValue::Param(reference)), Some(holder)) => {
                    gives.push((key, Source::Param(holder.clone(), reference.0.clone())));
                }
                _ => {}
            }
        }
    };
    let pipelines = namespace
        .pipelines
        .iter()
        .map(|(name, defined)| (name, &defined.value, &defined.file));
    visit_sites(pipelines, std::iter::empty(), &mut |_, _, _, site| {
        give(None, site);
    });
    for (name, defined) in &namespace.actions {
        let holder = [(name, &defined.value, &defined.file)];
        visit_sites(none(), holder, &mut |_, _, _, site| give(Some(name), site));
    }
    let mut reach: BTreeMap<(Name, Name), BTreeSet<String>> = BTreeMap::new();
    loop {
        let mut added = false;
        for (key, source) in &gives {
            let passed: u64 = match source {
                Source::Literal(text) => text.len() as u64,
                Source::Param(holder, param) => reach
                    .get(&(holder.clone(), param.clone()))
                    .map_or(0, |values| values.iter().map(|v| v.len() as u64).sum()),
            };
            if !budget.spend(passed) {
                let (action, _) = key;
                let file = &namespace.actions[action].file;
                let entry = EntryRef::new(EntryCategory::Action, action.as_str());
                let at = CallPath(Vec::new());
                return Err(budget.refused(Work::FollowingNames, file, Some(&entry), &at));
            }
            let values: Vec<String> = match source {
                Source::Literal(text) => vec![text.clone()],
                Source::Param(holder, param) => reach
                    .get(&(holder.clone(), param.clone()))
                    .map(|values| values.iter().cloned().collect())
                    .unwrap_or_default(),
            };
            let set = reach.entry(key.clone()).or_default();
            for value in values {
                added |= set.insert(value);
            }
        }
        if !added {
            return Ok(reach);
        }
    }
}

/// No pipelines, as [`visit_sites`] takes them.
fn none<'a>() -> std::iter::Empty<(&'a Name, &'a Pipeline, &'a SourceFile)> {
    std::iter::empty()
}

/// The edges of the invocation graph, by the action that makes them. Each name that reaches a
/// built-in's action parameter through a parameter pays a step; `Err` with the one
/// `expansion_too_large`, naming the action, once the budget is spent.
fn invocation_edges(
    namespace: &Namespace,
    budget: &mut Budget,
) -> Result<BTreeMap<Name, Vec<(Hop, Name)>>, Refusal> {
    let reach = literal_reach(namespace, budget)?;
    let mut edges: BTreeMap<Name, Vec<(Hop, Name)>> = BTreeMap::new();
    for (name, defined) in &namespace.actions {
        let mut out: Vec<(Hop, Name)> = Vec::new();
        let holder = [(name, &defined.value, &defined.file)];
        visit_sites(none(), holder, &mut |_, _, path, site| {
            let mut runs = |param: Option<&Name>, value: &str| {
                if let Ok(target) = Name::parse(value) {
                    let hop = Hop {
                        path: path.clone(),
                        param: param.cloned(),
                    };
                    out.push((hop, target));
                }
            };
            if let Some(called) = namespace.actions.get(&site.call) {
                runs(None, site.call.as_str());
                for (param, value) in &site.params {
                    if let (Some(ParamDecl::Action { .. }), ParamArg::Text(ParamValue::Value(v))) =
                        (called.value.params.get(param), value)
                    {
                        runs(Some(param), v);
                    }
                }
            } else if let Some(signature) = builtins::signature(site.call.as_str()) {
                for (param, value) in &site.params {
                    let action_valued = signature.params.iter().any(|sig| {
                        sig.name == param.as_str() && matches!(sig.ty, ParamType::Action { .. })
                    });
                    if !action_valued {
                        continue;
                    }
                    match value {
                        ParamArg::Text(ParamValue::Value(v)) => runs(Some(param), v),
                        ParamArg::Text(ParamValue::Param(reference)) => {
                            let key = (name.clone(), reference.0.clone());
                            for v in reach.get(&key).into_iter().flatten() {
                                if !budget.spend(STEP) {
                                    return;
                                }
                                runs(Some(param), v);
                            }
                        }
                        _ => {}
                    }
                }
            }
        });
        if budget.is_spent() {
            let entry = EntryRef::new(EntryCategory::Action, name.as_str());
            let at = CallPath(Vec::new());
            return Err(budget.refused(Work::FollowingNames, &defined.file, Some(&entry), &at));
        }
        edges.insert(name.clone(), out);
    }
    Ok(edges)
}

/// Refuses each cycle of the invocation graph, once per cycle, naming every call path on it from
/// its first action while the phase's findings have room, and how many more there are.
fn invocation_cycles(
    namespace: &Namespace,
    budget: &mut Budget,
    cap: &mut Findings,
) -> Result<Vec<LoadError>, Refusal> {
    let edges = invocation_edges(namespace, budget)?;
    let out = |name: &Name| edges.get(name).cloned().unwrap_or_default();
    let mut errors = Vec::new();
    for cycle in graph::cycles(namespace.actions.keys().cloned(), out) {
        if cap.is_full() {
            break;
        }
        let first = &cycle[0].0;
        let mut path = CallPath(Vec::new());
        let mut related = Vec::new();
        let mut hops = Vec::new();
        for (index, (node, hop)) in cycle.iter().enumerate() {
            let skip = usize::from(!path.0.is_empty());
            path.0.extend(hop.path.0.iter().skip(skip).cloned());
            let text = path.to_string();
            if !cap.room(2 * text.len()) {
                hops.push(format!("{} more", cycle.len() - index));
                break;
            }
            related.push((namespace.actions[node].file.clone(), path.clone()));
            hops.push(match &hop.param {
                Some(param) => format!("{text} (its `{param}` parameter)"),
                None => text,
            });
        }
        cap.push(
            &mut errors,
            LoadError::new(
                LoadErrorCode::InvocationCycle,
                namespace.actions[first].file.clone(),
                format!(
                    "the action `{first}` runs itself through {}",
                    hops.join(", ")
                ),
            )
            .with_entry(EntryRef::new(EntryCategory::Action, first.as_str()))
            .with_call_path(path)
            .with_related(related),
        );
    }
    Ok(errors)
}
