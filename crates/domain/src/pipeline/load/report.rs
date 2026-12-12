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
//! **Flow.** Each pipeline's flow graph has, per occurrence, an entry, a run, its after hooks, an
//! outcome dispatch per outcome and a status dispatch per status:
//!
//! - the entry runs the site's `before` hook, then the action's, then the run; the run goes to
//!   the action's `after` hook, then the site's, then every outcome dispatch;
//! - the run of a call that is not a sequence instance, and of every call in a hook, also goes to
//!   the status dispatches of the call site, since a hook's failure is a status of the call site;
//! - a sequence instance's run enters its first call-list site; the list's `done` and each
//!   `exit` go to the instance's after hooks and that outcome's dispatch, a propagated status to
//!   the instance's status dispatch;
//! - an outcome dispatch follows its resolved chain, which falls through to what follows the
//!   call: the next site of its call list, or the next entry of its chain; a status dispatch
//!   follows its handler, which passes the status up unless it ends in a control expression;
//! - control expressions act at the chain's root: `skip` goes to the site after it, `skip_to` and
//!   `restart` enter their target, a `restart` also enters the target's `rounds` entry `from` the
//!   root, `exit` leaves the call list, `stop` and `rematch` end the run, and `do_step` enters the
//!   guarded call of the `exceeded` chain it is reached from;
//! - a `rounds` entry's `exceeded` chain, rooted at its `from`, falls through to the site after
//!   that root; a `timeouts` step's chain falls through to the call's after hooks; a `rewind`
//!   chain ends the run;
//! - the entries are the pipeline's first call-list site and its trigger's `limit.exceeded`
//!   chain.
//!
//! **Safeguards.** A rule fires when a search from the entries reaches the run of a target
//! without passing the run of a guard: no review before merge when a `merge` is reached past no
//! `check_review` or `check_verdict`, and no approval before implementation when a call that
//! resolves to `implementing` is reached past no human call that resolves to
//! `awaiting approval`. Every `check_verdict` occurrence whose resolved mode is `dangerously-auto`
//! is listed with its call path and its `$setting` reference.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use super::driver::Ir;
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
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
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LeftOut {
    /// The safeguard.
    pub safeguard: Safeguard,
    /// The call paths of the targets some path reaches without it, sorted.
    pub reached: Vec<CallPath>,
}

/// A `check_verdict` call whose resolved mode is `dangerously-auto`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AutoCall {
    /// Its call path.
    pub path: CallPath,
    /// The `$setting.<path>` its mode was read through; `None` for a literal.
    pub setting: Option<SettingRef>,
}

/// A non-sequence call occurrence with its resolved lifecycle state.
#[derive(Debug, Clone, PartialEq, Eq)]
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
#[derive(Debug, Clone, Default, PartialEq, Eq)]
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
    let (reports, errors) = {
        let ir = &*ir;
        let found = walk::occurrences(ir);
        let resolved: Vec<Resolution> = found.iter().map(resolve).collect();
        let errors = refusals(&found, &resolved);
        let reports = if errors.is_empty() {
            ir.namespace
                .pipelines
                .keys()
                .map(|name| (name.clone(), pipeline_report(ir, name, &found, &resolved)))
                .collect()
        } else {
            BTreeMap::new()
        };
        (reports, errors)
    };
    if errors.is_empty() {
        ir.reports = reports;
    }
    errors
}

/// What an occurrence's state resolves to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Resolution {
    /// A call of a sequence, or of an unknown name: it has no state of its own.
    Skipped,
    /// Its state.
    State(WorkState),
    /// No state.
    Missing,
}

impl Resolution {
    fn state(self) -> Option<WorkState> {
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
fn resolve(o: &Occurrence<'_>) -> Resolution {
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

/// The report of pipeline `name`.
fn pipeline_report(
    ir: &Ir,
    name: &Name,
    found: &[Occurrence<'_>],
    resolved: &[Resolution],
) -> LoadReport {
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

    let flow = Flow::build(ir, name, found, &mine);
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

    LoadReport {
        left_out,
        dangerously_auto,
        states,
    }
}

/// A node of the flow graph.
type Node = usize;

/// A test of an occurrence, by its index in the walk's output.
type Predicate<'p> = dyn Fn(usize) -> bool + 'p;

/// The named nodes of the flow graph.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    /// The end of the run.
    End,
    /// An occurrence's entry, before its hooks.
    Enter(usize),
    /// An occurrence's run.
    Run(usize),
    /// An occurrence's after hooks.
    After(usize),
    /// A sequence instance's call list left with an outcome, before the instance's after hooks.
    Left(usize, Outcome),
    /// An occurrence's dispatch of an outcome.
    Dispatch(usize, Outcome),
    /// An occurrence's dispatch of a status.
    Status(usize, StatusKey),
    /// The `exceeded` chain of an occurrence's `rounds` entry.
    Rounds(usize, usize),
}

/// Where a status that is not caught goes.
#[derive(Debug, Clone, Copy)]
enum Up {
    /// To the enclosing call list's status exit.
    List,
    /// To the status dispatch of the call site whose hook holds the call.
    Holder(usize),
}

/// A call list of the flow: the occurrence that holds it, `None` for a pipeline's, and its
/// sites.
#[derive(Debug, Clone)]
struct List {
    holder: Option<usize>,
    sites: Vec<Option<usize>>,
    names: Vec<Name>,
}

/// What a chain's control expressions act on: the call list holding the root, the root's index
/// there, and the guarded call of the `exceeded` chain it is reached from.
#[derive(Debug, Clone, Copy)]
struct Cx {
    list: Option<usize>,
    root: usize,
    guarded: Option<usize>,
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
    keys: BTreeMap<Key, Node>,
    edges: Vec<Vec<Node>>,
    runs: Vec<Option<usize>>,
    wired: BTreeSet<usize>,
    chains: HashMap<(Option<usize>, Slot), Node>,
    entries: Vec<Node>,
}

impl<'r, 'a> Flow<'r, 'a> {
    /// The flow graph of pipeline `name`, whose occurrences are `mine`.
    fn build(ir: &'r Ir, name: &Name, found: &'r [Occurrence<'a>], mine: &[usize]) -> Flow<'r, 'a> {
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
            runs: Vec::new(),
            wired: BTreeSet::new(),
            chains: HashMap::new(),
            entries: Vec::new(),
        };
        let Some(defined) = ir.namespace.pipelines.get(name) else {
            return flow;
        };
        let pipeline = &defined.value;
        let list = flow.list(None, &pipeline.calls);
        let first = flow.first(list);
        flow.entries.push(first);
        if let Some(limit) = &pipeline.trigger.limit {
            let start = flow.chain(
                None,
                Slot::Limit,
                &limit.exceeded,
                Key::End,
                Cx::NONE,
                Up::List,
            );
            flow.entries.push(start);
        }
        flow
    }

    /// The node of `key`, added on first use.
    fn node(&mut self, key: Key) -> Node {
        if let Some(&node) = self.keys.get(&key) {
            return node;
        }
        let node = self.fresh();
        if let Key::Run(o) = key {
            self.runs[node] = Some(o);
        }
        self.keys.insert(key, node);
        node
    }

    /// A new unnamed node.
    fn fresh(&mut self) -> Node {
        self.edges.push(Vec::new());
        self.runs.push(None);
        self.edges.len() - 1
    }

    fn edge(&mut self, from: Node, to: Node) {
        self.edges[from].push(to);
    }

    /// Adds the call list `calls` held by `holder`, wiring every site, and returns its index.
    fn list(&mut self, holder: Option<usize>, calls: &[CallSite]) -> usize {
        let sites = (0..calls.len())
            .map(|link| self.index.get(&(holder, Slot::CallList, link)).copied())
            .collect();
        let names = calls.iter().map(|site| site_name(site).clone()).collect();
        let id = self.lists.len();
        self.lists.push(List {
            holder,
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
            let next = self.after(id, root);
            self.wire(o, next, cx, Up::List);
        }
        id
    }

    /// The node the call list `list` starts at.
    fn first(&mut self, list: usize) -> Node {
        self.from(list, 0)
    }

    /// The node of the first site of `list` at or after `at`, or its `done` exit.
    fn from(&mut self, list: usize, at: usize) -> Node {
        let site = self.lists[list]
            .sites
            .iter()
            .skip(at)
            .flatten()
            .next()
            .copied();
        match site {
            Some(o) => self.node(Key::Enter(o)),
            None => self.exit(list, &done()),
        }
    }

    /// The node after the site at `root` of `list`.
    fn after(&mut self, list: usize, root: usize) -> Node {
        self.from(list, root + 1)
    }

    /// The node `list` is left at with `outcome`.
    fn exit(&mut self, list: usize, outcome: &Outcome) -> Node {
        match self.lists[list].holder {
            None => self.node(Key::End),
            Some(holder) => self.left(holder, outcome),
        }
    }

    /// The node a status `status` of `list` propagates to.
    fn list_status(&mut self, list: Option<usize>, status: StatusKey) -> Node {
        match list.and_then(|list| self.lists[list].holder) {
            None => self.node(Key::End),
            Some(holder) => self.node(Key::Status(holder, status)),
        }
    }

    /// The node where the sequence instance `o` continues after its call list left with
    /// `outcome`: straight to that outcome's dispatch when it has no after hooks, else its after
    /// hooks.
    fn left(&mut self, o: usize, outcome: &Outcome) -> Node {
        let key = Key::Left(o, outcome.clone());
        if let Some(&node) = self.keys.get(&key) {
            return node;
        }
        let node = self.node(key);
        let site = self.found[o].site;
        let hooked = !site.after.0.is_empty()
            || self.found[o]
                .called
                .action()
                .is_some_and(|action| !action.after.0.is_empty());
        let to = if hooked {
            self.node(Key::After(o))
        } else {
            self.node(Key::Dispatch(o, outcome.clone()))
        };
        self.edge(node, to);
        node
    }

    /// The occurrence of the site named `name` in the call list of `cx`.
    fn named(&self, cx: Cx, name: &Name) -> Option<usize> {
        let list = &self.lists[cx.list?];
        let at = list.names.iter().position(|site| site == name)?;
        list.sites[at]
    }

    /// The node after the root of `cx`.
    fn past_root(&mut self, cx: Cx) -> Node {
        match cx.list {
            Some(list) => self.after(list, cx.root),
            None => self.node(Key::End),
        }
    }

    /// The node a status `status` caught nowhere at a call goes to.
    fn up(&mut self, up: Up, cx: Cx, status: StatusKey) -> Node {
        match up {
            Up::List => self.list_status(cx.list, status),
            Up::Holder(holder) => self.node(Key::Status(holder, status)),
        }
    }

    /// Wires the occurrence `o`, which falls through to `next`, in `cx`, its uncaught statuses
    /// going `up`.
    fn wire(&mut self, o: usize, next: Node, cx: Cx, up: Up) {
        if !self.wired.insert(o) {
            return;
        }
        let found = self.found;
        let occurrence = &found[o];
        let site = occurrence.site;
        let action = occurrence.called.action();
        let enter = self.node(Key::Enter(o));
        let run = self.node(Key::Run(o));
        let after = self.node(Key::After(o));

        // Before hooks: the site's, then the action's.
        let action_before = match action {
            Some(action) => self.chain(
                Some(o),
                Slot::ActionBefore,
                &action.before,
                Key::Run(o),
                cx,
                Up::Holder(o),
            ),
            None => run,
        };
        let before = self.chain_to(
            Some(o),
            Slot::SiteBefore,
            &site.before,
            action_before,
            cx,
            Up::Holder(o),
        );
        self.edge(enter, before);

        // The run.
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
                let list = self.list(Some(o), calls);
                let first = self.first(list);
                self.edge(run, first);
            }
            None => {
                self.edge(run, after);
                for status in STATUSES {
                    let caught = self.node(Key::Status(o, status));
                    self.edge(run, caught);
                }
            }
        }
        for (at, step) in site.timeouts.iter().enumerate() {
            let start = self.chain_to(Some(o), Slot::Timeout(at), &step.then, after, cx, Up::List);
            self.edge(run, start);
        }
        if let Some(action) = action {
            let start = self.chain(
                Some(o),
                Slot::Rewind,
                &action.rewind,
                Key::End,
                cx,
                Up::List,
            );
            self.edge(run, start);
        }

        // The routing, looked up by the occurrence's own key.
        let routing = self
            .ir
            .routing
            .get(&occurrence.path, site, occurrence.reach, occurrence.limit)
            .map(|call| &call.routing);
        let mut dispatches = Vec::new();
        if let Some(routing) = routing {
            for (outcome, route) in &routing.outcomes {
                let dispatch = self.node(Key::Dispatch(o, outcome.clone()));
                dispatches.push(dispatch);
                let slot = match route.source {
                    RouteSource::Site => Some(Slot::SiteOutcome(outcome.name().clone())),
                    RouteSource::SiteDefault => Some(Slot::SiteOutcome(default())),
                    RouteSource::Action => Some(Slot::ActionOutcome(outcome.name().clone())),
                    RouteSource::ActionDefault => Some(Slot::ActionOutcome(default())),
                    RouteSource::Unrouted => None,
                };
                let start = match slot {
                    Some(slot) => self.chain_to(Some(o), slot, &route.chain, next, cx, Up::List),
                    None => next,
                };
                self.edge(dispatch, start);
            }
            for (status, route) in &routing.statuses {
                let caught = self.node(Key::Status(o, *status));
                let passed = self.up(up, cx, *status);
                let slot = match route.source {
                    RouteSource::Site | RouteSource::SiteDefault => Some(Slot::SiteStatus(*status)),
                    RouteSource::Action | RouteSource::ActionDefault => {
                        Some(Slot::ActionStatus(*status))
                    }
                    RouteSource::Unrouted => None,
                };
                let start = match slot {
                    Some(slot) => self.chain_to(Some(o), slot, &route.chain, passed, cx, Up::List),
                    None => passed,
                };
                self.edge(caught, start);
            }
        } else {
            dispatches.push(next);
            for status in STATUSES {
                let caught = self.node(Key::Status(o, status));
                let passed = self.up(up, cx, status);
                self.edge(caught, passed);
            }
        }

        // After hooks: the action's, then the site's, then every outcome dispatch.
        let done_hooks = self.fresh();
        for dispatch in dispatches {
            self.edge(done_hooks, dispatch);
        }
        let site_after = self.chain_to(
            Some(o),
            Slot::SiteAfter,
            &site.after,
            done_hooks,
            cx,
            Up::Holder(o),
        );
        let action_after = match action {
            Some(action) => self.chain_to(
                Some(o),
                Slot::ActionAfter,
                &action.after,
                site_after,
                cx,
                Up::Holder(o),
            ),
            None => site_after,
        };
        self.edge(after, action_after);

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
                guarded: Some(o),
            };
            let past = self.past_root(issuer);
            let start = self.chain_to(
                Some(o),
                Slot::Rounds(at),
                &rounds.exceeded,
                past,
                issuer,
                Up::List,
            );
            let node = self.node(Key::Rounds(o, at));
            self.edge(node, start);
        }
    }

    /// [`Flow::chain_to`] with its end named by `end`.
    fn chain(
        &mut self,
        holder: Option<usize>,
        slot: Slot,
        chain: &Chain,
        end: Key,
        cx: Cx,
        up: Up,
    ) -> Node {
        let end = self.node(end);
        self.chain_to(holder, slot, chain, end, cx, up)
    }

    /// Wires `chain`, held by `holder` in `slot`, which falls through to `end`, in `cx`, once,
    /// and returns its start. Its calls' uncaught statuses go `up`; the run of a call in a hook
    /// also goes to the holder's status dispatches.
    fn chain_to(
        &mut self,
        holder: Option<usize>,
        slot: Slot,
        chain: &Chain,
        end: Node,
        cx: Cx,
        up: Up,
    ) -> Node {
        let key = (holder, slot.clone());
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
                    let enter = self.node(Key::Enter(call));
                    self.edge(at, enter);
                    self.wire(call, next, cx, up);
                    if hook && let Some(holder) = holder {
                        self.hook_failure(call, holder);
                    }
                    at = next;
                    continue;
                }
                ChainEntry::Reset(_) => continue,
                ChainEntry::Skip => vec![self.past_root(cx)],
                ChainEntry::Stop | ChainEntry::Rematch => vec![self.node(Key::End)],
                ChainEntry::SkipTo(name) => self
                    .named(cx, name)
                    .map(|target| self.node(Key::Enter(target)))
                    .into_iter()
                    .collect(),
                ChainEntry::Restart(name) => self.restart(cx, name),
                ChainEntry::Exit(outcome) => match cx.list {
                    Some(list) => vec![self.exit(list, outcome)],
                    None => vec![self.node(Key::End)],
                },
                ChainEntry::DoStep => cx
                    .guarded
                    .map(|guarded| self.node(Key::Enter(guarded)))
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
    fn hook_failure(&mut self, call: usize, holder: usize) {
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
        let run = self.node(Key::Run(call));
        for status in STATUSES {
            let caught = self.node(Key::Status(holder, status));
            self.edge(run, caught);
        }
    }

    /// The nodes a `restart` of `name` in `cx` goes to: its target's entry, and the `exceeded`
    /// chain of each of the target's `rounds` entries `from` the root.
    fn restart(&mut self, cx: Cx, name: &Name) -> Vec<Node> {
        let Some(target) = self.named(cx, name) else {
            return Vec::new();
        };
        let Some(list) = cx.list else {
            return Vec::new();
        };
        let root = self.lists[list].names[cx.root].clone();
        let mut to = vec![self.node(Key::Enter(target))];
        let site = self.found[target].site;
        for (at, rounds) in site.rounds.iter().enumerate() {
            if rounds.from == root {
                to.push(self.node(Key::Rounds(target, at)));
            }
        }
        to
    }

    /// The occurrences whose run `target` accepts that a search from the entries reaches without
    /// passing the run of an occurrence `guard` accepts.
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
            if let Some(o) = self.runs[node] {
                if target(o) {
                    reached.insert(o);
                }
                if guard(o) {
                    continue;
                }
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
