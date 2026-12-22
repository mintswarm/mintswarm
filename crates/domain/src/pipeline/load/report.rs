//! Phase 10: the load report. It resolves the lifecycle state of every non-sequence call
//! occurrence, and lists, per pipeline, the safeguards it leaves out and its `dangerously-auto`
//! call sites, into [`Ir::reports`](super::Ir::reports). It reads only the occurrence walk, the
//! resolved modes of phase 4 and the routing of phase 5.
//!
//! **States.** An occurrence whose called action is not a sequence resolves to its action's own
//! `state`; else to a built-in's fixed state, or `awaiting approval` for a human action; else to
//! its enclosing state, the nearest enclosing sequence's that declares one, up to the pipeline's.
//! An occurrence that resolves to none is refused (`no_state`), once per call path.
//!
//! **Flow.** Each pipeline's flow graph has, per occurrence, an entry, the end of its before
//! hooks, a run, a completion, and per outcome its after hooks and a dispatch, and a status
//! dispatch per status:
//!
//! - the entry runs the site's `before` hook, then the action's; where they end the call waits,
//!   and its run starts, or a `timeouts` step's chain runs, which lets the wait go on to the run
//!   unless it ends in a control expression;
//! - the run of a call that is not a sequence instance completes with each of its outcomes, or
//!   fails before completing to its status dispatches; the run of every call in a hook also goes
//!   to the status dispatches of its call site, since a hook's failure is a status of the call
//!   site;
//! - a sequence instance's run enters its first call-list site; the list's `done` and each
//!   `exit` leave the instance with that outcome, a propagated status goes to the instance's
//!   status dispatch;
//! - each outcome an occurrence is left with runs its after hooks, the action's then the site's,
//!   in a copy of their own that ends at that outcome's dispatch, so that the outcome stays
//!   exact;
//! - an outcome dispatch follows its resolved chain, which falls through to what follows the
//!   call: the next site of its call list, or the next entry of its chain; a status dispatch
//!   follows its handler, which passes the status up unless it ends in a control expression;
//! - control expressions act at the chain's root: `skip` goes to the site after it, `skip_to` and
//!   `restart` enter their target, a `restart` also enters the target's `rounds` entry `from` the
//!   root, `exit` leaves the call list, `stop` and `rematch` end the run, and `do_step` enters the
//!   guarded call of the `exceeded` chain it is reached from;
//! - a `rounds` entry's `exceeded` chain, rooted at its `from`, falls through to the site after
//!   that root; a `rewind` chain ends the run;
//! - the entries are the pipeline's first call-list site and its trigger's `limit.exceeded`
//!   chain.
//!
//! Phase 8 searches the same graph from the same entries for reachability ([`reached`]).
//!
//! **Limits.** One occurrence is wired once per copy, and an `after` hook gives each outcome it
//! runs for a copy of its own, so a call below nested `after` hooks is wired once per outcome of
//! every call above it. Each wired call therefore pays one step from the load's budget, and one
//! for each of its outcomes, timeout steps and `rounds` entries, once it is known not to be
//! wired yet. Past the budget the graph stops, and phase 8 or 10 gives one
//! `expansion_too_large` at that call, in place of its other errors.
//!
//! **Safeguards.** A rule fires when a search from the entries reaches the run of a target
//! without passing the completion of a guard: a guard counts only when its run completes with an
//! outcome, so a guard that fails, cannot proceed or times out does not, and neither does a
//! sequence holding one that its status leaves. No review before merge fires when a `merge` is
//! reached past no `check_review` or `check_verdict`, and no approval before implementation when
//! a call that resolves to `implementing` is reached past no human call that resolves to
//! `awaiting approval`. Every `check_verdict` occurrence whose resolved mode is `dangerously-auto`
//! is listed with its call path and its `$setting` reference.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use serde::{Deserialize, Serialize};

use super::driver::Ir;
use super::limits::{Budget, STEP, Work};
use super::resolve::site_name;
use super::routing::RouteSource;
use super::walk::{self, Called, LimitLevel, Occurrence, Reach, Slot};
use super::{LoadContext, LoadError, LoadErrorCode};
use crate::pipeline::action::{Action, ActionImpl, StatusKey, WorkState};
use crate::pipeline::call::{CallSite, Chain, ChainEntry};
use crate::pipeline::refs::{CallPath, SettingRef};
use crate::pipeline::scalar::{Name, Outcome};
use crate::projection::LifecycleState;
use crate::records::Mode;

/// A safeguard a pipeline can leave out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Safeguard {
    /// Some path from the pipeline's entries reaches a `merge` past no `check_review` or
    /// `check_verdict`.
    ReviewBeforeMerge,
    /// Some path from the pipeline's entries reaches a call that resolves to `implementing` past
    /// no human call that resolves to `awaiting approval`.
    ApprovalBeforeImplementation,
}

impl Safeguard {
    /// The safeguard as a report lists it.
    pub fn as_str(self) -> &'static str {
        match self {
            Safeguard::ReviewBeforeMerge => "no review before merge",
            Safeguard::ApprovalBeforeImplementation => "no approval before implementation",
        }
    }
}

/// A safeguard a pipeline leaves out, with the call paths of the targets reached without it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct LeftOut {
    /// The safeguard.
    pub safeguard: Safeguard,
    /// The call paths of the targets some path reaches without it, sorted.
    pub reached: Vec<CallPath>,
}

/// A `check_verdict` call whose resolved mode is `dangerously-auto`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct AutoCall {
    /// Its call path.
    pub path: CallPath,
    /// The `$setting.<path>` its mode was read through; `None` for a literal.
    pub setting: Option<SettingRef>,
}

/// A non-sequence call occurrence with its resolved lifecycle state.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct StatedCall {
    /// Its absolute call path.
    pub path: CallPath,
    /// The call site, substituted.
    pub site: CallSite,
    /// Whether it is reached from an `exceeded` chain in its frame.
    pub reach: Reach,
    /// Where it sits relative to a trigger's limit chain.
    pub limit: LimitLevel,
    /// Its resolved state.
    pub state: WorkState,
}

/// A pipeline's load report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct LoadReport {
    /// The safeguards it leaves out, in [`Safeguard`] order.
    pub left_out: Vec<LeftOut>,
    /// Its `check_verdict` calls whose mode resolves to `dangerously-auto`, by call path.
    pub dangerously_auto: Vec<AutoCall>,
    /// The resolved state of every non-sequence call occurrence, one per call path, site, reach,
    /// limit level and state, by call path.
    pub states: Vec<StatedCall>,
}

/// Phase 10: fills `ir.reports` when every occurrence resolves to a state, and returns a
/// `no_state` error per call path that does not.
pub(super) fn report(ir: &mut Ir, _: &LoadContext) -> Vec<LoadError> {
    let mut budget = std::mem::take(&mut ir.budget);
    let (reports, errors) = {
        let ir = &*ir;
        let found = walk::occurrences(ir);
        let resolved: Vec<Resolution> = found.iter().map(resolve).collect();
        let mut errors = refusals(&found, &resolved);
        let mut reports = BTreeMap::new();
        if errors.is_empty() {
            for name in ir.namespace.pipelines.keys() {
                match pipeline_report(ir, name, &found, &resolved, &mut budget) {
                    Ok(report) => {
                        reports.insert(name.clone(), report);
                    }
                    Err(refusal) => {
                        reports.clear();
                        errors = refusal.into_iter().collect();
                        break;
                    }
                }
            }
        }
        (reports, errors)
    };
    ir.budget = budget;
    if errors.is_empty() {
        ir.reports = reports;
    }
    errors
}

/// What an occurrence's state resolves to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Resolution {
    /// A call of a sequence, or of an unknown name: it has no state of its own.
    Skipped,
    /// Its state.
    State(WorkState),
    /// No state.
    Missing,
}

impl Resolution {
    pub(super) fn state(self) -> Option<WorkState> {
        match self {
            Resolution::State(state) => Some(state),
            Resolution::Skipped | Resolution::Missing => None,
        }
    }
}

/// `state` as a work state.
fn work(state: LifecycleState) -> WorkState {
    WorkState::new(state).expect("a built-in's fixed state and a human default are work states")
}

/// `o`'s state: its action's own, else a built-in's fixed state or a human action's default,
/// else its enclosing state.
pub(super) fn resolve(o: &Occurrence<'_>) -> Resolution {
    let own = match o.called {
        Called::Unknown => return Resolution::Skipped,
        Called::Builtin(signature) => signature.fixed_state.map(work),
        Called::Instance(action) | Called::Definition(action) => match action.impl_ {
            ActionImpl::Sequence { .. } => return Resolution::Skipped,
            ActionImpl::Human { .. } => action
                .state
                .or(Some(work(LifecycleState::AwaitingApproval))),
            _ => action.state,
        },
    };
    own.or(o.enclosing)
        .map_or(Resolution::Missing, Resolution::State)
}

/// A `no_state` error per call path of an occurrence that resolves to no state.
fn refusals(found: &[Occurrence<'_>], resolved: &[Resolution]) -> Vec<LoadError> {
    let mut seen = BTreeSet::new();
    found
        .iter()
        .zip(resolved)
        .filter(|(o, resolution)| {
            **resolution == Resolution::Missing && seen.insert(o.path.clone())
        })
        .map(|(o, _)| {
            LoadError::new(
                LoadErrorCode::NoState,
                o.file.clone(),
                format!(
                    "`{}` resolves to no lifecycle state: it declares no `state`, and neither \
                     does an enclosing sequence nor the pipeline",
                    o.site.call
                ),
            )
            .with_entry(o.entry.clone())
            .with_call_path(o.path.clone())
        })
        .collect()
}

/// The report of pipeline `name`; `Err` once its flow graph passes the budget, with the
/// refusal the first time it is given.
fn pipeline_report(
    ir: &Ir,
    name: &Name,
    found: &[Occurrence<'_>],
    resolved: &[Resolution],
    budget: &mut Budget,
) -> Result<LoadReport, Option<LoadError>> {
    let mine: Vec<usize> = (0..found.len())
        .filter(|&o| found[o].pipeline == name)
        .collect();

    let mut states: Vec<StatedCall> = Vec::new();
    for &o in &mine {
        let Some(state) = resolved[o].state() else {
            continue;
        };
        let occurrence = &found[o];
        let call = StatedCall {
            path: occurrence.path.clone(),
            site: occurrence.site.clone(),
            reach: occurrence.reach,
            limit: occurrence.limit,
            state,
        };
        if !states.contains(&call) {
            states.push(call);
        }
    }
    states.sort_by(|a, b| a.path.cmp(&b.path));

    let mut dangerously_auto: Vec<AutoCall> = Vec::new();
    for verdict in &ir.verdicts {
        let Some(mode) = &verdict.mode else {
            continue;
        };
        if verdict.pipeline != *name
            || verdict.site.call.as_str() != "check_verdict"
            || mode.value != Mode::DangerouslyAuto
        {
            continue;
        }
        let call = AutoCall {
            path: verdict.path.clone(),
            setting: mode.setting.clone(),
        };
        if !dangerously_auto.contains(&call) {
            dangerously_auto.push(call);
        }
    }
    dangerously_auto.sort_by(|a, b| a.path.cmp(&b.path));

    let flow = Flow::build(ir, name, found, &mine, budget)?;
    let builtin = |o: usize, names: &[&str]| matches!(found[o].called, Called::Builtin(signature) if names.contains(&signature.name));
    let human_approval = |o: usize| {
        matches!(
            found[o].called.action(),
            Some(Action {
                impl_: ActionImpl::Human { .. },
                ..
            })
        ) && resolved[o].state() == Some(work(LifecycleState::AwaitingApproval))
    };
    let implementing = |o: usize| resolved[o].state() == Some(work(LifecycleState::Implementing));
    let rules: [(Safeguard, &Predicate<'_>, &Predicate<'_>); 2] = [
        (
            Safeguard::ReviewBeforeMerge,
            &|o| builtin(o, &["check_review", "check_verdict"]),
            &|o| builtin(o, &["merge"]),
        ),
        (
            Safeguard::ApprovalBeforeImplementation,
            &human_approval,
            &implementing,
        ),
    ];
    let left_out = rules
        .into_iter()
        .filter_map(|(safeguard, guard, target)| {
            let reached: BTreeSet<CallPath> = flow
                .search(guard, target)
                .into_iter()
                .map(|o| found[o].path.clone())
                .collect();
            (!reached.is_empty()).then(|| LeftOut {
                safeguard,
                reached: reached.into_iter().collect(),
            })
        })
        .collect();

    Ok(LoadReport {
        left_out,
        dangerously_auto,
        states,
    })
}

/// The occurrences of `found`, by index, whose run a search from their pipeline's entries
/// reaches in its flow graph; `Err` once a graph passes the budget, with the refusal the first
/// time it is given.
pub(super) fn reached(
    ir: &Ir,
    found: &[Occurrence<'_>],
    budget: &mut Budget,
) -> Result<BTreeSet<usize>, Option<LoadError>> {
    let mut reached = BTreeSet::new();
    for name in ir.namespace.pipelines.keys() {
        let mine: Vec<usize> = (0..found.len())
            .filter(|&o| found[o].pipeline == name)
            .collect();
        let flow = Flow::build(ir, name, found, &mine, budget)?;
        reached.extend(flow.search(&|_| false, &|_| true));
    }
    Ok(reached)
}

/// A node of the flow graph.
type Node = usize;

/// A test of an occurrence, by its index in the walk's output.
type Predicate<'p> = dyn Fn(usize) -> bool + 'p;

/// A layer of the flow graph, a copy of part of it: `0` is the graph itself, and each outcome an
/// occurrence's after hooks run for gets a layer of its own, so that the hooks end at that
/// outcome's dispatch.
type Layer = usize;

/// The named nodes of a copy of the flow graph.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    /// The end of the run.
    End,
    /// An occurrence's entry, before its hooks.
    Enter(usize),
    /// Where an occurrence's before hooks end and its wait starts.
    Ready(usize),
    /// An occurrence's run, where a target is reached.
    Run(usize),
    /// An occurrence's run completed with an outcome, past which a guard counts.
    Complete(usize),
    /// An occurrence left with an outcome, before its after hooks.
    Left(usize, Outcome),
    /// An occurrence's dispatch of an outcome.
    Dispatch(usize, Outcome),
    /// An occurrence's dispatch of a status.
    Status(usize, StatusKey),
    /// The `exceeded` chain of an occurrence's `rounds` entry.
    Rounds(usize, usize),
}

/// What a node marks for the search: a target's run, or a guard's completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    Run(usize),
    Complete(usize),
}

/// Where a status that is not caught goes.
#[derive(Debug, Clone, Copy)]
enum Up {
    /// To the enclosing call list's status exit.
    List,
    /// To the status dispatch of the call site, in its copy, whose hook holds the call.
    Holder(usize, Layer),
}

/// A call list of the flow: the occurrence that holds it, `None` for a pipeline's, the copy it
/// is wired in, and its sites.
#[derive(Debug, Clone)]
struct List {
    holder: Option<usize>,
    copy: Layer,
    sites: Vec<Option<usize>>,
    names: Vec<Name>,
}

/// What a chain's control expressions act on: the call list holding the root, the root's index
/// there, and the guarded call, with its copy, of the `exceeded` chain it is reached from.
#[derive(Debug, Clone, Copy)]
struct Cx {
    list: Option<usize>,
    root: usize,
    guarded: Option<(usize, Layer)>,
}

impl Cx {
    /// A context with no call list: a trigger's limit chain.
    const NONE: Cx = Cx {
        list: None,
        root: 0,
        guarded: None,
    };
}

/// The two statuses a call site catches.
const STATUSES: [StatusKey; 2] = [StatusKey::Failed, StatusKey::CannotProceed];

/// A pipeline's flow graph.
struct Flow<'r, 'a> {
    ir: &'r Ir,
    found: &'r [Occurrence<'a>],
    index: HashMap<(Option<usize>, Slot, usize), usize>,
    lists: Vec<List>,
    keys: BTreeMap<(Layer, Key), Node>,
    edges: Vec<Vec<Node>>,
    marks: Vec<Option<Mark>>,
    wired: BTreeSet<(Layer, usize)>,
    chains: HashMap<(Layer, Option<usize>, Slot), Node>,
    copies: BTreeMap<(Layer, usize, Outcome), Layer>,
    entries: Vec<Node>,
    /// What the load has spent, while the graph is built.
    budget: Budget,
    /// The occurrence whose wiring the budget refused.
    refused: Option<usize>,
}

impl<'r, 'a> Flow<'r, 'a> {
    /// The flow graph of pipeline `name`, whose occurrences are `mine`, paid for from `budget`;
    /// `Err` once it passes the budget, with the refusal the first time it is given.
    fn build(
        ir: &'r Ir,
        name: &Name,
        found: &'r [Occurrence<'a>],
        mine: &[usize],
        budget: &mut Budget,
    ) -> Result<Flow<'r, 'a>, Option<LoadError>> {
        let mut flow = Flow::wired(ir, name, found, mine, std::mem::take(budget));
        *budget = std::mem::take(&mut flow.budget);
        match flow.refused {
            None => Ok(flow),
            Some(o) => {
                let occurrence = &found[o];
                Err(budget.refusal(
                    Work::BuildingTheFlow,
                    occurrence.file,
                    Some(&occurrence.entry),
                    &occurrence.path,
                ))
            }
        }
    }

    /// The flow graph of pipeline `name`, whose occurrences are `mine`, wired until `budget`
    /// refuses a call.
    fn wired(
        ir: &'r Ir,
        name: &Name,
        found: &'r [Occurrence<'a>],
        mine: &[usize],
        budget: Budget,
    ) -> Flow<'r, 'a> {
        let index = mine
            .iter()
            .map(|&o| ((found[o].holder, found[o].slot.clone(), found[o].link), o))
            .collect();
        let mut flow = Flow {
            ir,
            found,
            index,
            lists: Vec::new(),
            keys: BTreeMap::new(),
            edges: Vec::new(),
            marks: Vec::new(),
            wired: BTreeSet::new(),
            chains: HashMap::new(),
            copies: BTreeMap::new(),
            entries: Vec::new(),
            budget,
            refused: None,
        };
        let Some(defined) = ir.namespace.pipelines.get(name) else {
            return flow;
        };
        let pipeline = &defined.value;
        let list = flow.list(None, 0, &pipeline.calls);
        let first = flow.from(list, 0);
        flow.entries.push(first);
        if let Some(limit) = &pipeline.trigger.limit {
            let end = flow.end();
            let start = flow.chain(
                0,
                None,
                Slot::Limit,
                &limit.exceeded,
                end,
                Cx::NONE,
                Up::List,
            );
            flow.entries.push(start);
        }
        flow
    }

    /// The node of `key` in `copy`, added on first use.
    fn node(&mut self, copy: Layer, key: Key) -> Node {
        if let Some(&node) = self.keys.get(&(copy, key.clone())) {
            return node;
        }
        let node = self.fresh();
        self.marks[node] = match key {
            Key::Run(o) => Some(Mark::Run(o)),
            Key::Complete(o) => Some(Mark::Complete(o)),
            _ => None,
        };
        self.keys.insert((copy, key), node);
        node
    }

    /// The end of the run.
    fn end(&mut self) -> Node {
        self.node(0, Key::End)
    }

    /// A new unnamed node.
    fn fresh(&mut self) -> Node {
        self.edges.push(Vec::new());
        self.marks.push(None);
        self.edges.len() - 1
    }

    fn edge(&mut self, from: Node, to: Node) {
        self.edges[from].push(to);
    }

    /// Adds the call list `calls` held by `holder` in `copy`, wiring every site, and returns its
    /// index.
    fn list(&mut self, holder: Option<usize>, copy: Layer, calls: &[CallSite]) -> usize {
        let sites = (0..calls.len())
            .map(|link| self.index.get(&(holder, Slot::CallList, link)).copied())
            .collect();
        let names = calls.iter().map(|site| site_name(site).clone()).collect();
        let id = self.lists.len();
        self.lists.push(List {
            holder,
            copy,
            sites,
            names,
        });
        for root in 0..calls.len() {
            let Some(o) = self.lists[id].sites[root] else {
                continue;
            };
            let cx = Cx {
                list: Some(id),
                root,
                guarded: None,
            };
            let next = self.from(id, root + 1);
            self.wire(copy, o, next, cx, Up::List);
        }
        id
    }

    /// The entry of the first site of `list` at or after `at`, or its `done` exit.
    fn from(&mut self, list: usize, at: usize) -> Node {
        let site = self.lists[list]
            .sites
            .iter()
            .skip(at)
            .flatten()
            .next()
            .copied();
        let copy = self.lists[list].copy;
        match site {
            Some(o) => self.node(copy, Key::Enter(o)),
            None => self.exit(list, &done()),
        }
    }

    /// The node `list` is left at with `outcome`.
    fn exit(&mut self, list: usize, outcome: &Outcome) -> Node {
        let copy = self.lists[list].copy;
        match self.lists[list].holder {
            None => self.end(),
            Some(holder) => self.node(copy, Key::Left(holder, outcome.clone())),
        }
    }

    /// The node a status `status` of `list` propagates to.
    fn list_status(&mut self, list: Option<usize>, status: StatusKey) -> Node {
        let Some(list) = list else {
            return self.end();
        };
        let copy = self.lists[list].copy;
        match self.lists[list].holder {
            None => self.end(),
            Some(holder) => self.node(copy, Key::Status(holder, status)),
        }
    }

    /// The occurrence of the site named `name` in the call list of `cx`, with the list's copy.
    fn named(&self, cx: Cx, name: &Name) -> Option<(usize, Layer)> {
        let list = &self.lists[cx.list?];
        let at = list.names.iter().position(|site| site == name)?;
        list.sites[at].map(|o| (o, list.copy))
    }

    /// The node after the root of `cx`.
    fn past_root(&mut self, cx: Cx) -> Node {
        match cx.list {
            Some(list) => self.from(list, cx.root + 1),
            None => self.end(),
        }
    }

    /// The node a status `status` caught nowhere at a call goes to.
    fn up(&mut self, up: Up, cx: Cx, status: StatusKey) -> Node {
        match up {
            Up::List => self.list_status(cx.list, status),
            Up::Holder(holder, copy) => self.node(copy, Key::Status(holder, status)),
        }
    }

    /// Wires the occurrence `o` in `copy`, which falls through to `next`, in `cx`, its uncaught
    /// statuses going `up`.
    fn wire(&mut self, copy: Layer, o: usize, next: Node, cx: Cx, up: Up) {
        if self.refused.is_some() || !self.wired.insert((copy, o)) {
            return;
        }
        let found = self.found;
        let occurrence = &found[o];
        let site = occurrence.site;
        let outcomes = self
            .ir
            .routing
            .get(&occurrence.path, site, occurrence.reach, occurrence.limit)
            .map_or(0, |call| call.routing.outcomes.len());
        let steps = 1 + outcomes + site.timeouts.len() + site.rounds.len();
        if !self.budget.spend(STEP.saturating_mul(steps as u64)) {
            self.refused = Some(o);
            return;
        }
        let action = occurrence.called.action();
        let enter = self.node(copy, Key::Enter(o));
        let ready = self.node(copy, Key::Ready(o));
        let run = self.node(copy, Key::Run(o));
        let hooks = Up::Holder(o, copy);

        // Before hooks: the site's, then the action's, ending where the wait starts.
        let action_before = match action {
            Some(action) => self.chain(
                copy,
                Some(o),
                Slot::ActionBefore,
                &action.before,
                ready,
                cx,
                hooks,
            ),
            None => ready,
        };
        let before = self.chain(
            copy,
            Some(o),
            Slot::SiteBefore,
            &site.before,
            action_before,
            cx,
            hooks,
        );
        self.edge(enter, before);

        // The wait: the run, and each `timeouts` step, whose chain lets the wait go on.
        self.edge(ready, run);
        for (at, step) in site.timeouts.iter().enumerate() {
            let start = self.chain(
                copy,
                Some(o),
                Slot::Timeout(at),
                &step.then,
                run,
                cx,
                Up::List,
            );
            self.edge(ready, start);
        }

        // The routing, looked up by the occurrence's own key.
        let routing = self
            .ir
            .routing
            .get(&occurrence.path, site, occurrence.reach, occurrence.limit)
            .map(|call| &call.routing);
        let outcomes: Vec<Outcome> = routing
            .map(|routing| routing.outcomes.keys().cloned().collect())
            .unwrap_or_default();

        // The run: a sequence instance enters its call list; any other call completes with
        // each of its outcomes, or fails before completing.
        let sequence = match (occurrence.called, action) {
            (
                Called::Instance(_),
                Some(Action {
                    impl_: ActionImpl::Sequence { calls },
                    ..
                }),
            ) => Some(calls),
            _ => None,
        };
        match sequence {
            Some(calls) => {
                let list = self.list(Some(o), copy, calls);
                let first = self.from(list, 0);
                self.edge(run, first);
            }
            None => {
                let complete = self.node(copy, Key::Complete(o));
                self.edge(run, complete);
                for outcome in &outcomes {
                    let left = self.node(copy, Key::Left(o, outcome.clone()));
                    self.edge(complete, left);
                }
                if routing.is_none() {
                    self.edge(complete, next);
                }
                for status in STATUSES {
                    let caught = self.node(copy, Key::Status(o, status));
                    self.edge(run, caught);
                }
            }
        }
        if let Some(action) = action {
            let end = self.end();
            let start = self.chain(
                copy,
                Some(o),
                Slot::Rewind,
                &action.rewind,
                end,
                cx,
                Up::List,
            );
            self.edge(run, start);
        }

        // Each outcome: the after hooks, the action's then the site's, in a copy of their own,
        // then that outcome's dispatch.
        let hooked = !site.after.0.is_empty() || action.is_some_and(|a| !a.after.0.is_empty());
        for outcome in &outcomes {
            let left = self.node(copy, Key::Left(o, outcome.clone()));
            let dispatch = self.node(copy, Key::Dispatch(o, outcome.clone()));
            if !hooked {
                self.edge(left, dispatch);
                continue;
            }
            let next_copy = self.copies.len() + 1;
            let after = *self
                .copies
                .entry((copy, o, outcome.clone()))
                .or_insert(next_copy);
            let site_after = self.chain(
                after,
                Some(o),
                Slot::SiteAfter,
                &site.after,
                dispatch,
                cx,
                hooks,
            );
            let action_after = match action {
                Some(action) => self.chain(
                    after,
                    Some(o),
                    Slot::ActionAfter,
                    &action.after,
                    site_after,
                    cx,
                    hooks,
                ),
                None => site_after,
            };
            self.edge(left, action_after);
        }

        // The dispatches.
        if let Some(routing) = routing {
            for (outcome, route) in &routing.outcomes {
                let dispatch = self.node(copy, Key::Dispatch(o, outcome.clone()));
                let slot = match route.source {
                    RouteSource::Site => Some(Slot::SiteOutcome(outcome.name().clone())),
                    RouteSource::SiteDefault => Some(Slot::SiteOutcome(default())),
                    RouteSource::Action => Some(Slot::ActionOutcome(outcome.name().clone())),
                    RouteSource::ActionDefault => Some(Slot::ActionOutcome(default())),
                    RouteSource::Unrouted => None,
                };
                let start = match slot {
                    Some(slot) => self.chain(copy, Some(o), slot, &route.chain, next, cx, Up::List),
                    None => next,
                };
                self.edge(dispatch, start);
            }
            for (status, route) in &routing.statuses {
                let caught = self.node(copy, Key::Status(o, *status));
                let passed = self.up(up, cx, *status);
                let slot = match route.source {
                    RouteSource::Site | RouteSource::SiteDefault => Some(Slot::SiteStatus(*status)),
                    RouteSource::Action | RouteSource::ActionDefault => {
                        Some(Slot::ActionStatus(*status))
                    }
                    RouteSource::Unrouted => None,
                };
                let start = match slot {
                    Some(slot) => {
                        self.chain(copy, Some(o), slot, &route.chain, passed, cx, Up::List)
                    }
                    None => passed,
                };
                self.edge(caught, start);
            }
        } else {
            for status in STATUSES {
                let caught = self.node(copy, Key::Status(o, status));
                let passed = self.up(up, cx, status);
                self.edge(caught, passed);
            }
        }

        // The `rounds` entries' `exceeded` chains, rooted at their `from`.
        for (at, rounds) in site.rounds.iter().enumerate() {
            let Some(list) = cx.list else {
                continue;
            };
            let Some(root) = self.lists[list]
                .names
                .iter()
                .position(|name| *name == rounds.from)
            else {
                continue;
            };
            let issuer = Cx {
                list: Some(list),
                root,
                guarded: Some((o, copy)),
            };
            let past = self.past_root(issuer);
            let start = self.chain(
                copy,
                Some(o),
                Slot::Rounds(at),
                &rounds.exceeded,
                past,
                issuer,
                Up::List,
            );
            let node = self.node(copy, Key::Rounds(o, at));
            self.edge(node, start);
        }
    }

    /// Wires `chain`, held by `holder` in `slot`, in `copy`, which falls through to `end`, in
    /// `cx`, once, and returns its start. Its calls' uncaught statuses go `up`; the run of a call
    /// in a hook also goes to the holder's status dispatches.
    #[expect(
        clippy::too_many_arguments,
        reason = "a chain's place, copy, end and context are all independent"
    )]
    fn chain(
        &mut self,
        copy: Layer,
        holder: Option<usize>,
        slot: Slot,
        chain: &Chain,
        end: Node,
        cx: Cx,
        up: Up,
    ) -> Node {
        let key = (copy, holder, slot.clone());
        if let Some(&start) = self.chains.get(&key) {
            return start;
        }
        let start = self.fresh();
        self.chains.insert(key, start);
        let hook = matches!(
            slot,
            Slot::SiteBefore | Slot::SiteAfter | Slot::ActionBefore | Slot::ActionAfter
        );
        let mut at = start;
        for (link, entry) in chain.0.iter().enumerate() {
            let target = match entry {
                ChainEntry::Call(_) => {
                    let Some(&call) = self.index.get(&(holder, slot.clone(), link)) else {
                        continue;
                    };
                    let next = self.fresh();
                    let enter = self.node(copy, Key::Enter(call));
                    self.edge(at, enter);
                    self.wire(copy, call, next, cx, up);
                    if hook && let Up::Holder(holder, holder_copy) = up {
                        self.hook_failure(copy, call, holder, holder_copy);
                    }
                    at = next;
                    continue;
                }
                ChainEntry::Reset(_) => continue,
                ChainEntry::Skip => vec![self.past_root(cx)],
                ChainEntry::Stop | ChainEntry::Rematch => vec![self.end()],
                ChainEntry::SkipTo(name) => self
                    .named(cx, name)
                    .map(|(target, copy)| self.node(copy, Key::Enter(target)))
                    .into_iter()
                    .collect(),
                ChainEntry::Restart(name) => self.restart(cx, name),
                ChainEntry::Exit(outcome) => match cx.list {
                    Some(list) => vec![self.exit(list, outcome)],
                    None => vec![self.end()],
                },
                ChainEntry::DoStep => cx
                    .guarded
                    .map(|(guarded, copy)| self.node(copy, Key::Enter(guarded)))
                    .into_iter()
                    .collect(),
            };
            for to in target {
                self.edge(at, to);
            }
            return start;
        }
        self.edge(at, end);
        start
    }

    /// The run of `call`, a call in a hook of `holder`, also goes to `holder`'s status
    /// dispatches, unless `call` is a sequence instance, whose failures leave its call list.
    fn hook_failure(&mut self, copy: Layer, call: usize, holder: usize, holder_copy: Layer) {
        let sequence = matches!(
            self.found[call].called,
            Called::Instance(Action {
                impl_: ActionImpl::Sequence { .. },
                ..
            })
        );
        if sequence {
            return;
        }
        let run = self.node(copy, Key::Run(call));
        for status in STATUSES {
            let caught = self.node(holder_copy, Key::Status(holder, status));
            self.edge(run, caught);
        }
    }

    /// The nodes a `restart` of `name` in `cx` goes to: its target's entry, and the `exceeded`
    /// chain of each of the target's `rounds` entries `from` the root.
    fn restart(&mut self, cx: Cx, name: &Name) -> Vec<Node> {
        let Some((target, copy)) = self.named(cx, name) else {
            return Vec::new();
        };
        let Some(list) = cx.list else {
            return Vec::new();
        };
        let root = self.lists[list].names[cx.root].clone();
        let mut to = vec![self.node(copy, Key::Enter(target))];
        let site = self.found[target].site;
        for (at, rounds) in site.rounds.iter().enumerate() {
            if rounds.from == root {
                to.push(self.node(copy, Key::Rounds(target, at)));
            }
        }
        to
    }

    /// The occurrences whose run `target` accepts that a search from the entries reaches without
    /// passing the completion of an occurrence `guard` accepts.
    fn search(&self, guard: &Predicate<'_>, target: &Predicate<'_>) -> BTreeSet<usize> {
        let mut seen = vec![false; self.edges.len()];
        let mut queue: VecDeque<Node> = VecDeque::new();
        for &entry in &self.entries {
            if !seen[entry] {
                seen[entry] = true;
                queue.push_back(entry);
            }
        }
        let mut reached = BTreeSet::new();
        while let Some(node) = queue.pop_front() {
            match self.marks[node] {
                Some(Mark::Run(o)) if target(o) => {
                    reached.insert(o);
                }
                Some(Mark::Complete(o)) if guard(o) => continue,
                _ => {}
            }
            for &next in &self.edges[node] {
                if !seen[next] {
                    seen[next] = true;
                    queue.push_back(next);
                }
            }
        }
        reached
    }
}

/// The outcome `done`.
fn done() -> Outcome {
    Outcome::parse("done").expect("`done` is an outcome")
}

/// The routing key `default`.
fn default() -> Name {
    Name::parse("default").expect("`default` is a name")
}
