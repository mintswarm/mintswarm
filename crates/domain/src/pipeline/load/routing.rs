//! Phase 5: routing. Every written chain is checked once per definition, every call occurrence
//! of the call-path table once per call path, and each occurrence's routing is resolved into the
//! routing table ([`RoutingTable`]) for the later phases and the program.
//!
//! The definition pass reads the namespace: every pipeline's and sequence action's call list,
//! every action's own chains and every trigger's `limit.exceeded` chain. A chain written on the
//! call site at index `i` of a call list has its root at `i`; a `rounds` entry's `exceeded` chain
//! has its root at its `from`; the chains of a call site written in a chain inherit its root. An
//! action's own chains and a limit chain, and every chain below them, have no call list. It
//! refuses:
//!
//! - a control expression before the last entry of its chain (`control_not_last`), except in a
//!   limit chain and below it, where every control expression is refused anyway;
//! - a `restart`, `skip_to`, `rounds` `from` or `reset` naming no call site of the call list that
//!   holds the root (`unknown_position`), a `restart` after the root or a `skip_to` at or before
//!   it (`wrong_direction`);
//! - a `restart`, `skip_to` or `exit` in an action's own chains (`positional_in_action`);
//! - a `reset` in a chain whose last entry is not a `restart`, or that has no call list
//!   (`misplaced_reset`);
//! - a `do_step` other than as a top-level entry of an outcome chain of a human call site or of a
//!   human action's own map (`misplaced_do_step`);
//! - a control expression as a top-level entry of a limit chain (`limit_control`).
//!
//! One cause gives one error: where a chain has no call list, positions and directions are not
//! checked, and below a root that does not resolve, only the unknown `from` is reported.
//!
//! The occurrence pass reads the occurrence walk with its reach and limit level, and refuses:
//!
//! - an outcome of a called sequence, other than `done`, that its call site leaves unrouted
//!   (`unrouted_outcome`);
//! - a human call whose resolved outcome routing holds a top-level `do_step`, unless it is reached
//!   from an `exceeded` chain (`misplaced_do_step`);
//! - at [`LimitLevel::Chain`], a top-level control expression in the call site's chains or in the
//!   called action's own chains, and at [`LimitLevel::Sequence`], a top-level `stop` or `rematch`
//!   there (`limit_control`). A call at [`LimitLevel::Chain`] gets no `misplaced_do_step`.
//!
//! Findings fold as phase 4's do, kept while the phase's text has room.
//!
//! Each occurrence pays from the load's budget before its routes are copied: the size of its call
//! site; for each route its outcome or status, [`ROUTE_BYTES`] and the size of its whole chain;
//! and, for a call in a sequence's call list, the size of that sequence's call site, which the
//! program repeats in the call's place. Past the budget the phase gives one
//! `expansion_too_large` at the occurrence.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use super::driver::{Ir, Namespace};
use super::limits::{Budget, Findings, ROUTE_BYTES, Refusal, Work, refusal_errors, size};
use super::resolve::site_name;
use super::typecheck::{Finding, fold, known_outcomes};
use super::walk::{self, Called, LimitLevel, Occurrence, Reach};
use super::{EntryCategory, EntryRef, LoadContext, LoadError, LoadErrorCode, SourceFile};
use crate::pipeline::action::{Action, ActionImpl, StatusKey};
use crate::pipeline::builtins;
use crate::pipeline::call::{CallSite, Chain, ChainEntry};
use crate::pipeline::refs::CallPath;
use crate::pipeline::scalar::{Name, Outcome};

/// Where a resolved route comes from, in the order of the outcome-map switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RouteSource {
    /// The call site's entry.
    Site,
    /// The called action's entry.
    Action,
    /// The call site's `default`.
    SiteDefault,
    /// The called action's `default`.
    ActionDefault,
    /// No entry: an outcome falls through, a status propagates.
    Unrouted,
}

/// A resolved route: where it comes from, and its chain, empty when unrouted.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct Route {
    /// Where it comes from.
    pub source: RouteSource,
    /// The chain that runs.
    pub chain: Chain,
}

/// A call's resolved routing: one route per outcome it can return, and one per caught status.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct Routing {
    /// The route of each outcome: a namespace action's known outcomes, a built-in's signature
    /// outcomes, narrowed to the events an event list call site names.
    pub outcomes: BTreeMap<Outcome, Route>,
    /// The route of each status `on_status` catches.
    pub statuses: BTreeMap<StatusKey, Route>,
}

/// A call occurrence with its resolved routing.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RoutedCall {
    /// The call site, substituted.
    pub site: CallSite,
    /// Whether it is reached from an `exceeded` chain in its frame.
    pub reach: Reach,
    /// Where it sits relative to a trigger's limit chain.
    pub limit: LimitLevel,
    /// Its resolved routing.
    pub routing: Routing,
}

/// The routing table: every call occurrence's resolved routing, by absolute call path. A path
/// may hold more than one entry: a held call and a call-list row of one name, or one call site
/// under different reach or limit levels; the table keeps one entry per path, site, reach and
/// limit level.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RoutingTable {
    /// The entries at each call path.
    pub calls: BTreeMap<CallPath, Vec<RoutedCall>>,
}

impl RoutingTable {
    /// The entry of the occurrence at `path` with `site`, `reach` and `limit`.
    pub fn get(
        &self,
        path: &CallPath,
        site: &CallSite,
        reach: Reach,
        limit: LimitLevel,
    ) -> Option<&RoutedCall> {
        self.calls
            .get(path)?
            .iter()
            .find(|call| call.site == *site && call.reach == reach && call.limit == limit)
    }

    /// Every entry at `path` with `site`, whatever its reach and limit level.
    pub fn entries<'a>(
        &'a self,
        path: &CallPath,
        site: &'a CallSite,
    ) -> impl Iterator<Item = &'a RoutedCall> + 'a {
        self.calls
            .get(path)
            .into_iter()
            .flatten()
            .filter(move |call| call.site == *site)
    }

    /// Adds `call` at `path`, unless an entry of its site, reach and limit level is there.
    fn insert(&mut self, path: CallPath, call: RoutedCall) {
        let entries = self.calls.entry(path).or_default();
        let known = entries.iter().any(|entry| {
            entry.site == call.site && entry.reach == call.reach && entry.limit == call.limit
        });
        if !known {
            entries.push(call);
        }
    }
}

/// Phase 5: fills `ir.routing`, and returns every error the routing checks find, folded.
pub(super) fn routing(ir: &mut Ir, _: &LoadContext) -> Vec<LoadError> {
    let mut budget = std::mem::take(&mut ir.budget);
    let cap = std::mem::take(&mut ir.findings);
    let (resolved, findings, cap) = {
        let ir = &*ir;
        let found = walk::occurrences(ir);
        match resolve(&found, &mut budget) {
            Err(limit) => (Err(limit), Vec::new(), cap),
            Ok(table) => {
                let mut checker = Checker {
                    namespace: &ir.namespace,
                    findings: Vec::new(),
                    cap,
                };
                checker.definitions();
                for occurrence in &found {
                    checker.occurrence(occurrence, &table);
                }
                (Ok(table), checker.findings, checker.cap)
            }
        }
    };
    ir.budget = budget;
    ir.findings = cap;
    match resolved {
        Ok(table) => {
            ir.routing = table;
            fold(findings)
        }
        Err(limit) => refusal_errors(limit),
    }
}

/// The routing table of `found`, each occurrence paying before its routes are copied; `Err` with
/// the one `expansion_too_large` once the budget is spent.
fn resolve(found: &[Occurrence<'_>], budget: &mut Budget) -> Result<RoutingTable, Refusal> {
    let mut table = RoutingTable::default();
    let mut chains: HashMap<*const Chain, u64> = HashMap::new();
    let mut holders: HashMap<usize, u64> = HashMap::new();
    for o in found {
        if table.get(&o.path, o.site, o.reach, o.limit).is_some() {
            continue;
        }
        let Some(routes) = routes_of(o) else {
            continue;
        };
        let mut units = size(o.site);
        for (key, _, chain) in routes.outcomes.iter().chain(&routes.statuses) {
            let chain = chain.map_or(0, |chain| {
                *chains
                    .entry(std::ptr::from_ref(chain))
                    .or_insert_with(|| size(chain))
            });
            units = units
                .saturating_add(*key as u64)
                .saturating_add(ROUTE_BYTES)
                .saturating_add(chain);
        }
        if let (Some(holder), walk::Slot::CallList) = (o.holder, &o.slot) {
            let site = *holders
                .entry(holder)
                .or_insert_with(|| size(found[holder].site));
            units = units.saturating_add(site);
        }
        if !budget.spend(units) {
            let at = &o.path;
            return Err(budget.refused(Work::ResolvingRoutes, o.file, Some(&o.entry), at));
        }
        let call = RoutedCall {
            site: o.site.clone(),
            reach: o.reach,
            limit: o.limit,
            routing: routes.into_routing(),
        };
        table.insert(o.path.clone(), call);
    }
    Ok(table)
}

/// `o`'s routes found by reference, before any chain is copied: each outcome and status with the
/// length of its name, where its route comes from and its chain, `None` when unrouted.
struct Routes<'a> {
    outcomes: Vec<(usize, (Key, RouteSource), Option<&'a Chain>)>,
    statuses: Vec<(usize, (Key, RouteSource), Option<&'a Chain>)>,
}

/// An outcome or a status a route is kept under.
#[derive(Debug, Clone)]
enum Key {
    Outcome(Outcome),
    Status(StatusKey),
}

impl Routes<'_> {
    /// The routing, each chain copied.
    fn into_routing(self) -> Routing {
        let mut routing = Routing::default();
        for (_, (key, source), chain) in self.outcomes.into_iter().chain(self.statuses) {
            let route = match chain {
                Some(chain) => route(source, chain),
                None => unrouted(),
            };
            match key {
                Key::Outcome(outcome) => {
                    routing.outcomes.insert(outcome, route);
                }
                Key::Status(status) => {
                    routing.statuses.insert(status, route);
                }
            }
        }
        routing
    }
}

/// `o`'s routes, found by reference: each outcome by the outcome-map switch, each status by the
/// site's handler, then the action's. `None` for a call of an unknown name.
fn routes_of<'a>(o: &Occurrence<'a>) -> Option<Routes<'a>> {
    let (outcomes, action): (Vec<Outcome>, Option<&'a Action>) = match o.called {
        Called::Builtin(signature) => (
            builtins::known_outcomes(signature, &o.site.params)
                .into_iter()
                .filter_map(|outcome| Outcome::parse(outcome).ok())
                .collect(),
            None,
        ),
        Called::Instance(action) | Called::Definition(action) => (
            known_outcomes(action)
                .iter()
                .filter_map(|outcome| Outcome::parse(outcome).ok())
                .collect(),
            Some(action),
        ),
        Called::Unknown => return None,
    };
    let action_outcomes = action.map(|action| &action.outcome);
    let action_statuses = action.map(|action| &action.on_status);
    let default = Name::parse("default").expect("`default` is a name");
    let outcomes = outcomes
        .into_iter()
        .map(|outcome| {
            let key = outcome.name();
            let (source, chain) = [
                (RouteSource::Site, o.site.outcome.get(key)),
                (
                    RouteSource::Action,
                    action_outcomes.and_then(|map| map.get(key)),
                ),
                (RouteSource::SiteDefault, o.site.outcome.get(&default)),
                (
                    RouteSource::ActionDefault,
                    action_outcomes.and_then(|map| map.get(&default)),
                ),
            ]
            .into_iter()
            .find_map(|(source, chain)| chain.map(|chain| (source, Some(chain))))
            .unwrap_or((RouteSource::Unrouted, None));
            let length = outcome.as_str().len();
            (length, (Key::Outcome(outcome), source), chain)
        })
        .collect();
    let statuses = [StatusKey::Failed, StatusKey::CannotProceed]
        .into_iter()
        .map(|status| {
            let own = action_statuses.and_then(|map| map.get(&status));
            let (source, chain) = match (o.site.on_status.get(&status), own) {
                (Some(chain), _) => (RouteSource::Site, Some(chain)),
                (None, Some(chain)) => (RouteSource::Action, Some(chain)),
                (None, None) => (RouteSource::Unrouted, None),
            };
            (size(&status) as usize, (Key::Status(status), source), chain)
        })
        .collect();
    Some(Routes { outcomes, statuses })
}

fn route(source: RouteSource, chain: &Chain) -> Route {
    Route {
        source,
        chain: chain.clone(),
    }
}

fn unrouted() -> Route {
    Route {
        source: RouteSource::Unrouted,
        chain: Chain::default(),
    }
}

/// A control expression's word, `None` for a call or a `reset`.
fn control(entry: &ChainEntry) -> Option<&'static str> {
    match entry {
        ChainEntry::DoStep => Some("do_step"),
        ChainEntry::Skip => Some("skip"),
        ChainEntry::Stop => Some("stop"),
        ChainEntry::Rematch => Some("rematch"),
        ChainEntry::Restart(_) => Some("restart"),
        ChainEntry::SkipTo(_) => Some("skip_to"),
        ChainEntry::Exit(_) => Some("exit"),
        ChainEntry::Call(_) | ChainEntry::Reset(_) => None,
    }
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

/// What a chain is written within.
#[derive(Debug, Clone, Copy)]
enum Within<'a> {
    /// A call list, with the root's index there, `None` when the root does not resolve.
    CallList(&'a [CallSite], Option<usize>),
    /// An action's own chains.
    Action,
    /// A trigger's limit chain.
    Limit,
}

/// Where a chain is written: its file, entry, its owner's definition path, and what it is
/// within.
#[derive(Debug, Clone)]
struct Scope<'a> {
    file: &'a SourceFile,
    entry: &'a EntryRef,
    path: CallPath,
    within: Within<'a>,
}

impl<'a> Scope<'a> {
    /// The scope of the chains of `site`, written in a chain of this scope.
    fn site(&self, site: &CallSite) -> Scope<'a> {
        Scope {
            path: below(&self.path, site_name(site)),
            ..self.clone()
        }
    }

    /// The call list and the root's index, when both resolve.
    fn root(&self) -> Option<(&'a [CallSite], usize)> {
        match self.within {
            Within::CallList(list, Some(root)) => Some((list, root)),
            _ => None,
        }
    }
}

/// Which map of its owner a chain is written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// An outcome map, under an outcome or `default`.
    Outcome,
    /// Any other: `on_status`, a hook, `rewind`, an `exceeded` chain or a timeout's `then`.
    Other,
}

/// The checker: the namespace, and the findings so far with the text they hold.
struct Checker<'a> {
    namespace: &'a Namespace,
    findings: Vec<Finding>,
    cap: Findings,
}

impl Checker<'_> {
    /// Whether the findings have room for one more of `message` at `path`.
    fn room(&mut self, message: &str, path: &CallPath) -> bool {
        let path: usize = path.0.iter().map(|name| name.as_str().len() + 1).sum();
        self.cap.room(message.len() + path)
    }

    /// Adds a finding of the definition pass, folding only on its place and `detail`.
    fn written(&mut self, scope: &Scope<'_>, code: LoadErrorCode, detail: &str, message: String) {
        if !self.room(&message, &scope.path) {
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

    /// Whether `call` names a namespace human action.
    fn human(&self, call: &Name) -> bool {
        self.namespace
            .actions
            .get(call)
            .is_some_and(|defined| matches!(defined.value.impl_, ActionImpl::Human { .. }))
    }

    /// The definition pass over every pipeline and action.
    fn definitions(&mut self) {
        let namespace = self.namespace;
        for (name, defined) in &namespace.pipelines {
            let pipeline = &defined.value;
            let entry = EntryRef::new(EntryCategory::Pipeline, name.as_str());
            let root = CallPath(vec![name.clone()]);
            self.call_list(&defined.file, &entry, &root, &pipeline.calls);
            if let Some(limit) = &pipeline.trigger.limit {
                let scope = Scope {
                    file: &defined.file,
                    entry: &entry,
                    path: root,
                    within: Within::Limit,
                };
                self.chain(&scope, &limit.exceeded, Slot::Other, false, true);
            }
        }
        for (name, defined) in &namespace.actions {
            let action = &defined.value;
            let entry = EntryRef::new(EntryCategory::Action, name.as_str());
            let root = CallPath(vec![name.clone()]);
            if let ActionImpl::Sequence { calls } = &action.impl_ {
                self.call_list(&defined.file, &entry, &root, calls);
            }
            let scope = Scope {
                file: &defined.file,
                entry: &entry,
                path: root,
                within: Within::Action,
            };
            let human = matches!(action.impl_, ActionImpl::Human { .. });
            for chain in action.outcome.values() {
                self.chain(&scope, chain, Slot::Outcome, human, false);
            }
            let others =
                action
                    .on_status
                    .values()
                    .chain([&action.before, &action.after, &action.rewind]);
            for chain in others {
                self.chain(&scope, chain, Slot::Other, human, false);
            }
        }
    }

    /// Checks the chains of every call site of `calls`, held by `entry` at `root`.
    fn call_list(
        &mut self,
        file: &SourceFile,
        entry: &EntryRef,
        root: &CallPath,
        calls: &[CallSite],
    ) {
        for (index, site) in calls.iter().enumerate() {
            let scope = Scope {
                file,
                entry,
                path: below(root, site_name(site)),
                within: Within::CallList(calls, Some(index)),
            };
            self.site(&scope, site);
        }
    }

    /// Checks the chains of `site`, whose own scope is `scope`.
    fn site(&mut self, scope: &Scope<'_>, site: &CallSite) {
        let human = self.human(&site.call);
        for chain in site.outcome.values() {
            self.chain(scope, chain, Slot::Outcome, human, false);
        }
        for chain in site.on_status.values() {
            self.chain(scope, chain, Slot::Other, human, false);
        }
        for rounds in &site.rounds {
            let mut exceeded = scope.clone();
            if let Within::CallList(list, root) = scope.within {
                let from = position(list, &rounds.from);
                if root.is_some() && from.is_none() {
                    self.written(
                        scope,
                        LoadErrorCode::UnknownPosition,
                        &format!("rounds {}", rounds.from),
                        format!(
                            "the `rounds` entry's `from: {}` names no call site of the enclosing \
                             call list",
                            rounds.from
                        ),
                    );
                }
                exceeded.within = Within::CallList(list, root.and(from));
            }
            self.chain(&exceeded, &rounds.exceeded, Slot::Other, human, false);
        }
        let others = site
            .timeouts
            .iter()
            .map(|step| &step.then)
            .chain([&site.before, &site.after]);
        for chain in others {
            self.chain(scope, chain, Slot::Other, human, false);
        }
    }

    /// Checks `chain`, written in `slot` of its owner at `scope`; `human` when the owner is a
    /// human call site or action, `limit` when it is a trigger's limit chain itself.
    fn chain(&mut self, scope: &Scope<'_>, chain: &Chain, slot: Slot, human: bool, limit: bool) {
        let entries = &chain.0;
        // Below a limit chain every control expression is refused wherever it stands, so its
        // place is not a second cause.
        let early = entries
            .iter()
            .take(entries.len().saturating_sub(1))
            .find_map(control);
        if let Some(word) = early
            && !limit
            && !matches!(scope.within, Within::Limit)
        {
            self.written(
                scope,
                LoadErrorCode::ControlNotLast,
                word,
                format!("`{word}` is a control expression, which only a chain's last entry may be"),
            );
        }
        for entry in entries {
            if limit && let Some(word) = control(entry) {
                self.written(
                    scope,
                    LoadErrorCode::LimitControl,
                    word,
                    format!(
                        "`{word}` in a trigger's limit chain, which runs outside any run and may \
                         only call actions"
                    ),
                );
                continue;
            }
            match entry {
                ChainEntry::Call(site) => self.site(&scope.site(site), site),
                ChainEntry::DoStep => {
                    let legal = slot == Slot::Outcome && human;
                    if !legal && !matches!(scope.within, Within::Limit) {
                        self.written(
                            scope,
                            LoadErrorCode::MisplacedDoStep,
                            "do_step",
                            "`do_step` is legal only as an outcome of a human action reached \
                             from an `exceeded` chain"
                                .to_owned(),
                        );
                    }
                }
                ChainEntry::Restart(target) => self.positional(scope, "restart", Some(target)),
                ChainEntry::SkipTo(target) => self.positional(scope, "skip_to", Some(target)),
                ChainEntry::Exit(_) => self.positional(scope, "exit", None),
                ChainEntry::Reset(reset) => {
                    if let Some((list, _)) = scope.root() {
                        for (key, name) in [("call", &reset.call), ("rounds", &reset.rounds)] {
                            if position(list, name).is_none() {
                                self.written(
                                    scope,
                                    LoadErrorCode::UnknownPosition,
                                    &format!("reset {key} {name}"),
                                    format!(
                                        "the `reset`'s `{key}: {name}` names no call site of the \
                                         enclosing call list"
                                    ),
                                );
                            }
                        }
                    }
                }
                ChainEntry::Skip | ChainEntry::Stop | ChainEntry::Rematch => {}
            }
        }
        if entries
            .iter()
            .any(|entry| matches!(entry, ChainEntry::Reset(_)))
        {
            let problem = match scope.within {
                Within::CallList(..) => (!matches!(entries.last(), Some(ChainEntry::Restart(_))))
                    .then_some(
                        "a `reset` is legal only in a chain that ends in a backward transfer, a \
                         `restart`",
                    ),
                Within::Action | Within::Limit => Some(
                    "a `reset` is legal only in a chain that ends in a backward transfer, which \
                     an action's own chains and a trigger's limit chain cannot make",
                ),
            };
            if let Some(message) = problem {
                self.written(
                    scope,
                    LoadErrorCode::MisplacedReset,
                    "reset",
                    message.to_owned(),
                );
            }
        }
    }

    /// Checks the positional control `form`, naming `target` unless it is an `exit`.
    fn positional(&mut self, scope: &Scope<'_>, form: &str, target: Option<&Name>) {
        if matches!(scope.within, Within::Action) {
            self.written(
                scope,
                LoadErrorCode::PositionalInAction,
                form,
                format!("`{form}` appears only on call sites, never in an action's own chains"),
            );
            return;
        }
        let (Some((list, root)), Some(target)) = (scope.root(), target) else {
            return;
        };
        let detail = format!("{form} {target}");
        let Some(index) = position(list, target) else {
            self.written(
                scope,
                LoadErrorCode::UnknownPosition,
                &detail,
                format!("`{form}: {target}` names no call site of the enclosing call list"),
            );
            return;
        };
        let root_name = site_name(&list[root]);
        let wrong = match form {
            "restart" => (index > root).then(|| {
                format!(
                    "`restart: {target}` jumps forwards; a `restart` goes back to `{root_name}` or \
                     a call site before it"
                )
            }),
            _ => (index <= root)
                .then(|| format!("`skip_to: {target}` does not jump forwards, past `{root_name}`")),
        };
        if let Some(message) = wrong {
            self.written(scope, LoadErrorCode::WrongDirection, &detail, message);
        }
    }

    /// Adds a finding of the occurrence `o`, folding on `key`.
    fn at(
        &mut self,
        o: &Occurrence<'_>,
        file: &SourceFile,
        entry: &EntryRef,
        code: LoadErrorCode,
        key: Vec<String>,
        message: String,
    ) {
        if !self.room(&message, &o.path) {
            return;
        }
        self.findings.push(Finding {
            code,
            key,
            file: file.clone(),
            entry: entry.clone(),
            path: o.path.clone(),
            message,
            bound: None,
        });
    }

    /// The occurrence pass's checks of `o`, its routing read from `table`.
    fn occurrence(&mut self, o: &Occurrence<'_>, table: &RoutingTable) {
        let Some(routed) = table.get(&o.path, o.site, o.reach, o.limit) else {
            return;
        };
        let call = o.site.call.as_str();
        if let Some(action) = o.called.action() {
            if matches!(action.impl_, ActionImpl::Sequence { .. }) {
                self.exhaustive(o, call, &routed.routing);
            }
            if matches!(action.impl_, ActionImpl::Human { .. })
                && o.limit != LimitLevel::Chain
                && o.reach == Reach::Ordinary
            {
                self.do_step(o, call, &routed.routing);
            }
        }
        if o.limit != LimitLevel::Outside {
            self.limit(o);
        }
    }

    /// Refuses each outcome of the called sequence, other than `done`, that `o` leaves unrouted.
    fn exhaustive(&mut self, o: &Occurrence<'_>, call: &str, routing: &Routing) {
        for (outcome, route) in &routing.outcomes {
            if outcome.as_str() == "done" || route.source != RouteSource::Unrouted {
                continue;
            }
            self.at(
                o,
                o.file,
                &o.entry,
                LoadErrorCode::UnroutedOutcome,
                vec![call.to_owned(), outcome.to_string(), o.entry.to_string()],
                format!(
                    "`{call}` can return `{outcome}`, which this call site leaves unrouted; \
                     route it, or acknowledge it with `[]`"
                ),
            );
        }
    }

    /// Refuses a top-level `do_step` in the resolved outcome routing of `o`, a human call not
    /// reached from an `exceeded` chain.
    fn do_step(&mut self, o: &Occurrence<'_>, call: &str, routing: &Routing) {
        let outcomes: Vec<String> = routing
            .outcomes
            .iter()
            .filter(|(_, route)| route.chain.0.contains(&ChainEntry::DoStep))
            .map(|(outcome, _)| format!("`{outcome}`"))
            .collect();
        if outcomes.is_empty() {
            return;
        }
        let listed = outcomes.join(", ");
        self.at(
            o,
            o.file,
            &o.entry,
            LoadErrorCode::MisplacedDoStep,
            vec![call.to_owned(), listed.clone(), o.entry.to_string()],
            format!(
                "`{call}` routes {listed} to `do_step`, but this call is not reached from an \
                 `exceeded` chain"
            ),
        );
    }

    /// Refuses the control expressions `o`'s limit level refuses, as top-level entries of its
    /// call site's chains and of the called action's own chains.
    fn limit(&mut self, o: &Occurrence<'_>) {
        let refused = |entry: &ChainEntry| match o.limit {
            LimitLevel::Chain => control(entry),
            LimitLevel::Sequence => match entry {
                ChainEntry::Stop => Some("stop"),
                ChainEntry::Rematch => Some("rematch"),
                _ => None,
            },
            LimitLevel::Outside => None,
        };
        let message = |word: &str| match o.limit {
            LimitLevel::Sequence => format!(
                "`{word}` in a sequence called from a trigger's limit chain, which has no run to \
                 act on"
            ),
            _ => format!(
                "`{word}` below a trigger's limit chain, which runs outside any run and may only \
                 call actions"
            ),
        };
        let level = match o.limit {
            LimitLevel::Sequence => "sequence",
            LimitLevel::Chain | LimitLevel::Outside => "chain",
        };
        let site = o.site;
        let site_words: Vec<&str> = site
            .outcome
            .values()
            .chain(site.on_status.values())
            .chain(site.rounds.iter().map(|rounds| &rounds.exceeded))
            .chain(site.timeouts.iter().map(|step| &step.then))
            .chain([&site.before, &site.after])
            .flat_map(|chain| chain.0.iter().filter_map(refused))
            .collect();
        for word in site_words {
            self.at(
                o,
                o.file,
                &o.entry,
                LoadErrorCode::LimitControl,
                vec![o.path.to_string(), level.to_owned(), word.to_owned()],
                message(word),
            );
        }
        let Some(action) = o.called.action() else {
            return;
        };
        let Some(defined) = self.namespace.actions.get(&site.call) else {
            return;
        };
        let own_words: Vec<&str> = action
            .outcome
            .values()
            .chain(action.on_status.values())
            .chain([&action.before, &action.after, &action.rewind])
            .flat_map(|chain| chain.0.iter().filter_map(refused))
            .collect();
        let entry = EntryRef::new(EntryCategory::Action, site.call.as_str());
        for word in own_words {
            self.at(
                o,
                &defined.file,
                &entry,
                LoadErrorCode::LimitControl,
                vec![
                    site.call.to_string(),
                    format!("own {level}"),
                    word.to_owned(),
                ],
                message(word),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::json;

    use super::*;
    use crate::pipeline::load::{DocumentSet, Driver, LoadInput, Phase};

    #[test]
    fn every_walk_occurrence_has_its_routing() {
        let mut loops = json!({
            "impl": { "kind": "sequence", "calls": [{ "call": "w", "as": "again" }] },
        });
        loops["before"] = json!([{ "call": "loops" }]);
        let actions = json!({
            "w": { "impl": { "kind": "agent", "agent": "g" }, "outcomes": ["ok", "bad"] },
            "s": { "impl": { "kind": "sequence", "calls": [
                { "call": "w", "outcome": { "bad": [{ "exit": "x" }] } },
            ] } },
            "holder": {
                "impl": { "kind": "agent", "agent": "g" },
                "after": [{ "call": "s", "outcome": { "x": [] } }],
            },
            "loops": loops,
        });
        let pipelines = json!({
            "p": {
                "trigger": {
                    "issue": { "type": "Task" },
                    "limit": { "per": "pr", "group": "g", "max": 1, "exceeded": [
                        "w",
                        "escalate",
                        { "call": "s", "outcome": { "x": [] } },
                    ] },
                },
                "calls": [
                    { "call": "w", "after": [{ "call": "merge_work_branch" }], "rounds": [
                        { "from": "r", "max": 1, "exceeded": [{ "call": "s", "outcome": { "x": [] } }] },
                    ] },
                    { "call": "w", "as": "r", "outcome": { "bad": [{ "restart": "w" }] } },
                    { "call": "holder" },
                    { "call": "loops" },
                    { "call": "await_event", "params": { "events": ["merged", "closed"] } },
                ],
            },
        });
        let document = json!({
            "version": 1,
            "agents": { "g": {} },
            "actions": actions,
            "pipelines": pipelines,
        });
        let input = LoadInput {
            project: DocumentSet {
                documents: vec![("pipelines/a.yaml".to_owned(), document)],
                listing: [("pipelines/a.yaml".to_owned(), "0".repeat(64))].into(),
                contents: Default::default(),
            },
            packs: Vec::new(),
        };
        let ir = Driver::through(Phase::ROUTING)
            .run(input, &LoadContext::default())
            .unwrap_or_else(|failure| panic!("{failure}"));
        let found = walk::occurrences(&ir);
        assert!(found.len() > 10, "{found:#?}");
        let statuses = BTreeSet::from([StatusKey::Failed, StatusKey::CannotProceed]);
        for o in &found {
            let routed = ir
                .routing
                .get(&o.path, o.site, o.reach, o.limit)
                .unwrap_or_else(|| panic!("no routing at {}: {o:#?}", o.path));
            let expected: BTreeSet<String> = match o.called {
                Called::Builtin(signature) if signature.name == "await_event" => {
                    BTreeSet::from(["merged".to_owned(), "closed".to_owned()])
                }
                Called::Builtin(signature) => {
                    signature.outcomes.iter().map(|o| (*o).to_owned()).collect()
                }
                Called::Instance(action) | Called::Definition(action) => known_outcomes(action),
                Called::Unknown => panic!("an unknown call at {}", o.path),
            };
            let got: BTreeSet<String> = routed
                .routing
                .outcomes
                .keys()
                .map(ToString::to_string)
                .collect();
            assert_eq!(got, expected, "{}", o.path);
            let caught: BTreeSet<StatusKey> = routed.routing.statuses.keys().copied().collect();
            assert_eq!(caught, statuses, "{}", o.path);
        }
        let kinds = |pick: fn(&Occurrence<'_>) -> bool| found.iter().any(pick);
        assert!(
            kinds(|o| matches!(o.called, Called::Builtin(_))),
            "a built-in"
        );
        assert!(
            kinds(|o| matches!(o.called, Called::Builtin(s) if s.name == "await_event")),
            "an await_event call"
        );
        assert!(
            kinds(|o| matches!(o.called, Called::Definition(_))),
            "a cut call"
        );
        assert!(
            kinds(|o| o.reach == Reach::Exceeded),
            "an exceeded chain call"
        );
        assert!(
            kinds(|o| o.limit == LimitLevel::Chain),
            "a limit chain call"
        );
        assert!(
            kinds(|o| o.limit == LimitLevel::Sequence),
            "a limit sequence site"
        );
    }
}
