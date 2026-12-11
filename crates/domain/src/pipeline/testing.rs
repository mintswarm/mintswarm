//! A counter simulation over one call list, for tests, behind the `test-fixtures` feature.
//!
//! [`FrameView`] is a view of one call-list occurrence, keyed by call path: its sites in order,
//! each with its guards and one route per outcome, and the call list's counters, ranked. It is
//! built here from the loader's intermediate representation ([`FrameView::from_ir`]); the
//! compiled program, a table keyed by call path too, gives the same view. [`simulate`] runs the
//! view under a [`Script`] of outcomes and returns a [`Run`]: the ending, the transfers that went
//! ahead, the final counters and a trace of events.
//!
//! It models counters, held resets and positions only, as `pipelines.md` §6.4 states them:
//!
//! - a guarded `restart` below its counter's `max` applies its chain's resets, raises the counter
//!   and moves back to its target;
//! - at `max` it is cancelled, its chain's resets are held, and the guard's `exceeded` chain runs
//!   with the `from` call site as its root;
//! - a `do_step` ending that chain applies the held resets and runs the guarded call once more,
//!   raising no counter; every other ending drops them: `skip` or a fall-through resumes after
//!   `from`, a `restart` makes another guarded transfer, `skip_to` moves forwards, and `exit`,
//!   `stop` and `rematch` end the run.
//!
//! Hooks, statuses and timeouts are not modelled, so it is not an engine.

use std::collections::BTreeMap;
use std::fmt;

use super::action::ActionImpl;
use super::call::{CallSite, Chain, ChainEntry};
use super::load::{CallListLoops, EntryCategory, EntryRef, Ir, Reach, RoutedCall};
use super::refs::CallPath;
use super::scalar::{Name, Outcome};

/// What the view or the simulation could not do.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SimError {
    /// The call path names no pipeline and no sequence call of the table.
    NoCallList(CallPath),
    /// A call has no routing at its call path.
    NoRouting(CallPath),
    /// A `restart`, `skip_to` or `rounds` `from` naming no site of the call list.
    UnknownSite(Name),
    /// A `reset` naming no counter of the call list.
    UnknownCounter {
        /// The guarded call.
        call: Name,
        /// The `from` call site.
        rounds: Name,
    },
    /// A `restart` whose target has no guard from the chain's root.
    Unguarded {
        /// The `restart` target.
        target: Name,
        /// The chain's root.
        from: Name,
    },
    /// A `do_step` outside an `exceeded` chain.
    MisplacedDoStep(CallPath),
    /// A visit the script gives no outcome for.
    Unscripted {
        /// The call path visited.
        path: CallPath,
        /// The visit's number, from 1.
        visit: u32,
    },
    /// A scripted outcome the call cannot return.
    UnknownOutcome {
        /// The call path visited.
        path: CallPath,
        /// The scripted outcome.
        outcome: Outcome,
    },
}

impl fmt::Display for SimError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SimError::NoCallList(path) => write!(f, "`{path}` names no call list"),
            SimError::NoRouting(path) => write!(f, "`{path}` has no routing"),
            SimError::UnknownSite(name) => write!(f, "`{name}` names no site of the call list"),
            SimError::UnknownCounter { call, rounds } => {
                write!(f, "no counter `({call}, {rounds})`")
            }
            SimError::Unguarded { target, from } => {
                write!(f, "`restart: {target}` from `{from}` has no guard")
            }
            SimError::MisplacedDoStep(path) => {
                write!(f, "`do_step` at `{path}` outside an `exceeded` chain")
            }
            SimError::Unscripted { path, visit } => {
                write!(f, "visit {visit} of `{path}` has no scripted outcome")
            }
            SimError::UnknownOutcome { path, outcome } => {
                write!(f, "`{path}` cannot return the scripted outcome `{outcome}`")
            }
        }
    }
}

impl std::error::Error for SimError {}

/// A counter of the call list, by rank.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CounterView {
    /// The guarded call.
    pub guarded: Name,
    /// The `from` call site.
    pub from: Name,
    /// Its bound.
    pub max: u32,
    /// Its rank, 0 the highest, equal to its index.
    pub rank: usize,
}

/// A control expression ending a route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    /// `do_step`.
    DoStep,
    /// `skip`.
    Skip,
    /// `{ skip_to: <call> }`.
    SkipTo(Name),
    /// `{ restart: <call> }`.
    Restart(Name),
    /// `{ exit: <outcome> }`.
    Exit(Outcome),
    /// `stop`.
    Stop,
    /// `rematch`.
    Rematch,
}

/// One step of a route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// A `reset` of the counter at this index.
    Reset(usize),
    /// A call, with its own routed outcomes.
    Call(CallView),
    /// The control expression that ends the route.
    Control(Control),
}

/// A route: its steps; a route without a control expression falls through.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Route(pub Vec<Step>);

/// A call: its call path and one route per outcome it can return.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallView {
    /// Its absolute call path.
    pub path: CallPath,
    /// The route of each outcome.
    pub outcomes: BTreeMap<Outcome, Route>,
}

/// A guard of a site: a `rounds` entry with its counter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guard {
    /// The `from` call site.
    pub from: Name,
    /// The index of its counter.
    pub counter: usize,
    /// Its bound.
    pub max: u32,
    /// Its counter's rank.
    pub rank: usize,
    /// The `exceeded` chain's route.
    pub exceeded: Route,
}

/// A site of the call list: its name, its call and its guards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteView {
    /// Its name in the call list.
    pub name: Name,
    /// Its call.
    pub call: CallView,
    /// Its guards, one per `rounds` entry with a counter.
    pub guards: Vec<Guard>,
}

/// A view of one call-list occurrence: its call path, sites and counters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameView {
    /// The call path of the occurrence: a pipeline's name, or a sequence call's path.
    pub path: CallPath,
    /// The sites, in order.
    pub sites: Vec<SiteView>,
    /// The counters, by rank, highest first.
    pub counters: Vec<CounterView>,
}

/// A call site's name in its call list: its `as:`, else its `call`.
fn site_name(site: &CallSite) -> &Name {
    site.as_.as_ref().unwrap_or(&site.call)
}

/// `path`, then `name`.
fn below(path: &CallPath, name: &Name) -> CallPath {
    let mut path = path.clone();
    path.0.push(name.clone());
    path
}

/// Reads the routing of one call list out of the IR.
struct Builder<'a> {
    ir: &'a Ir,
    loops: &'a CallListLoops,
}

impl<'a> Builder<'a> {
    /// The routing entry of `site` at `path` with `reach`.
    fn routed(
        &self,
        path: &CallPath,
        site: &CallSite,
        reach: Reach,
    ) -> Result<&'a RoutedCall, SimError> {
        let entries = self.ir.routing.calls.get(path);
        let mut candidates = entries.into_iter().flatten();
        candidates
            .clone()
            .find(|call| call.site == *site && call.reach == reach)
            .or_else(|| candidates.find(|call| call.reach == reach))
            .ok_or_else(|| SimError::NoRouting(path.clone()))
    }

    /// The view of the call `routed` at `path`.
    fn call(
        &self,
        path: &CallPath,
        routed: &RoutedCall,
        reach: Reach,
    ) -> Result<CallView, SimError> {
        let mut outcomes = BTreeMap::new();
        for (outcome, route) in &routed.routing.outcomes {
            outcomes.insert(outcome.clone(), self.route(path, &route.chain, reach)?);
        }
        Ok(CallView {
            path: path.clone(),
            outcomes,
        })
    }

    /// The route of `chain`, written on the call at `owner`.
    fn route(&self, owner: &CallPath, chain: &Chain, reach: Reach) -> Result<Route, SimError> {
        let mut steps = Vec::new();
        for entry in &chain.0 {
            let step = match entry {
                ChainEntry::Call(site) => {
                    let path = below(owner, site_name(site));
                    let routed = self.routed(&path, site, reach)?;
                    Step::Call(self.call(&path, routed, reach)?)
                }
                ChainEntry::Reset(reset) => {
                    let counter =
                        self.loops
                            .counter(&reset.call, &reset.rounds)
                            .ok_or_else(|| SimError::UnknownCounter {
                                call: reset.call.clone(),
                                rounds: reset.rounds.clone(),
                            })?;
                    Step::Reset(counter)
                }
                ChainEntry::DoStep => Step::Control(Control::DoStep),
                ChainEntry::Skip => Step::Control(Control::Skip),
                ChainEntry::Stop => Step::Control(Control::Stop),
                ChainEntry::Rematch => Step::Control(Control::Rematch),
                ChainEntry::Restart(target) => Step::Control(Control::Restart(target.clone())),
                ChainEntry::SkipTo(target) => Step::Control(Control::SkipTo(target.clone())),
                ChainEntry::Exit(outcome) => Step::Control(Control::Exit(outcome.clone())),
            };
            steps.push(step);
        }
        Ok(Route(steps))
    }
}

impl FrameView {
    /// The view of the call list that `path` expands: a pipeline's name, or the call path of a
    /// sequence call in the call-path table.
    pub fn from_ir(ir: &Ir, path: &CallPath) -> Result<FrameView, SimError> {
        let missing = || SimError::NoCallList(path.clone());
        let (holder, calls) = match path.0.as_slice() {
            [name] if ir.namespace.pipelines.contains_key(name) => (
                EntryRef::new(EntryCategory::Pipeline, name.as_str()),
                &ir.namespace.pipelines[name].value.calls,
            ),
            _ => {
                let row = ir.table.rows.get(path).ok_or_else(missing)?;
                let Some(ActionImpl::Sequence { calls }) =
                    row.action.as_ref().map(|action| &action.impl_)
                else {
                    return Err(missing());
                };
                (
                    EntryRef::new(EntryCategory::Action, row.site.call.as_str()),
                    calls,
                )
            }
        };
        let loops = ir.loops.get(&holder).ok_or_else(missing)?;
        let builder = Builder { ir, loops };
        let mut sites = Vec::new();
        for site in calls {
            let site_path = below(path, site_name(site));
            let routed = builder.routed(&site_path, site, Reach::Ordinary)?;
            let call = builder.call(&site_path, routed, Reach::Ordinary)?;
            let mut guards = Vec::new();
            for rounds in &routed.site.rounds {
                let Some(counter) = loops.counter(site_name(site), &rounds.from) else {
                    continue;
                };
                guards.push(Guard {
                    from: rounds.from.clone(),
                    counter,
                    max: rounds.max,
                    rank: loops.counters[counter].rank,
                    exceeded: builder.route(&site_path, &rounds.exceeded, Reach::Exceeded)?,
                });
            }
            sites.push(SiteView {
                name: site_name(site).clone(),
                call,
                guards,
            });
        }
        let counters = loops
            .counters
            .iter()
            .map(|counter| CounterView {
                guarded: counter.guarded.clone(),
                from: counter.from.clone(),
                max: counter.max,
                rank: counter.rank,
            })
            .collect();
        Ok(FrameView {
            path: path.clone(),
            sites,
            counters,
        })
    }

    /// The index of the site named `name`.
    fn index(&self, name: &Name) -> Result<usize, SimError> {
        self.sites
            .iter()
            .position(|site| site.name == *name)
            .ok_or_else(|| SimError::UnknownSite(name.clone()))
    }
}

/// The outcomes a simulation's calls return: a default per call path, and overrides per visit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Script {
    defaults: BTreeMap<CallPath, Outcome>,
    overrides: BTreeMap<(CallPath, u32), Outcome>,
}

impl Script {
    /// An empty script.
    pub fn new() -> Script {
        Script::default()
    }

    /// The script, with `outcome` returned by every visit of `path` that no override names.
    pub fn with_default(mut self, path: CallPath, outcome: Outcome) -> Script {
        self.defaults.insert(path, outcome);
        self
    }

    /// The script, with `outcome` returned by the visit numbered `visit`, from 1, of `path`.
    pub fn with_override(mut self, path: CallPath, visit: u32, outcome: Outcome) -> Script {
        self.overrides.insert((path, visit), outcome);
        self
    }

    /// The outcome of the visit numbered `visit` of `path`.
    fn outcome(&self, path: &CallPath, visit: u32) -> Option<&Outcome> {
        self.overrides
            .get(&(path.clone(), visit))
            .or_else(|| self.defaults.get(path))
    }
}

/// How a simulated run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ending {
    /// Control passed the last site.
    Done,
    /// `{ exit: <outcome> }`.
    Exit(Outcome),
    /// `stop`.
    Stop,
    /// `rematch`.
    Rematch,
    /// The step limit was reached.
    StepLimit,
}

/// What happened at one point of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventKind {
    /// A call returned the outcome.
    Visit {
        /// Its call path.
        path: CallPath,
        /// The outcome it returned.
        outcome: Outcome,
    },
    /// A guarded transfer went ahead, raising the counter at this index.
    TransferAhead(usize),
    /// A guarded transfer was cancelled at the counter's bound.
    TransferCancelled(usize),
    /// A reset of a transfer that went ahead zeroed the counter at this index.
    ResetApplied(usize),
    /// A `do_step` applied the held resets of these counters.
    HeldApplied(Vec<usize>),
    /// An `exceeded` chain's ending dropped the held resets of these counters.
    HeldDropped(Vec<usize>),
    /// A `do_step` runs the guarded call once more.
    DoStep(Name),
}

/// An event, with every counter's value after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// What happened.
    pub kind: EventKind,
    /// The counters after it, by rank.
    pub counters: Vec<u32>,
}

/// A simulated run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    /// How it ended.
    pub ending: Ending,
    /// The transfers that went ahead, per counter.
    pub transfers: Vec<u32>,
    /// The final counters.
    pub counters: Vec<u32>,
    /// Every event, in order.
    pub trace: Vec<Event>,
}

/// Why a simulation stopped short of an ending.
enum Halt {
    Limit,
    Fail(SimError),
}

impl From<SimError> for Halt {
    fn from(error: SimError) -> Halt {
        Halt::Fail(error)
    }
}

/// Where control goes next.
enum Next {
    At(usize),
    End(Ending),
}

/// A control expression a route ended in, with the resets of its chain.
type Ended = Option<(Control, Vec<usize>)>;

struct Sim<'a> {
    view: &'a FrameView,
    script: &'a Script,
    counters: Vec<u32>,
    transfers: Vec<u32>,
    visits: BTreeMap<CallPath, u32>,
    trace: Vec<Event>,
    steps: usize,
    limit: usize,
}

impl Sim<'_> {
    fn event(&mut self, kind: EventKind) {
        let counters = self.counters.clone();
        self.trace.push(Event { kind, counters });
    }

    /// Counts a step, stopping at the limit.
    fn tick(&mut self) -> Result<(), Halt> {
        self.steps += 1;
        if self.steps > self.limit {
            Err(Halt::Limit)
        } else {
            Ok(())
        }
    }

    /// Runs `call` under the script and its outcome's route.
    fn call(&mut self, call: &CallView) -> Result<Ended, Halt> {
        self.tick()?;
        let visit = {
            let count = self.visits.entry(call.path.clone()).or_default();
            *count += 1;
            *count
        };
        let path = call.path.clone();
        let outcome =
            self.script
                .outcome(&path, visit)
                .cloned()
                .ok_or_else(|| SimError::Unscripted {
                    path: path.clone(),
                    visit,
                })?;
        let route = call
            .outcomes
            .get(&outcome)
            .ok_or_else(|| SimError::UnknownOutcome {
                path: path.clone(),
                outcome: outcome.clone(),
            })?;
        self.event(EventKind::Visit { path, outcome });
        self.route(route)
    }

    /// Runs `route`: its calls in order, until a control expression ends it.
    fn route(&mut self, route: &Route) -> Result<Ended, Halt> {
        let mut resets = Vec::new();
        for step in &route.0 {
            match step {
                Step::Reset(counter) => resets.push(*counter),
                Step::Call(call) => {
                    if let Some(ended) = self.call(call)? {
                        return Ok(Some(ended));
                    }
                }
                Step::Control(control) => return Ok(Some((control.clone(), resets))),
            }
        }
        Ok(None)
    }

    /// Where a control expression of an ordinary chain rooted at `root` sends control.
    fn control(&mut self, root: usize, control: Control, resets: Vec<usize>) -> Result<Next, Halt> {
        Ok(match control {
            Control::Skip => Next::At(root + 1),
            Control::SkipTo(target) => Next::At(self.view.index(&target)?),
            Control::Restart(target) => return self.transfer(root, target, resets),
            Control::Exit(outcome) => Next::End(Ending::Exit(outcome)),
            Control::Stop => Next::End(Ending::Stop),
            Control::Rematch => Next::End(Ending::Rematch),
            Control::DoStep => {
                let path = self.view.sites[root].call.path.clone();
                return Err(SimError::MisplacedDoStep(path).into());
            }
        })
    }

    /// Drops `held`, noting it when it holds a reset.
    fn drop_held(&mut self, held: Vec<usize>) {
        if !held.is_empty() {
            self.event(EventKind::HeldDropped(held));
        }
    }

    /// A guarded transfer to `target` from the chain rooted at `root`, with its chain's
    /// `resets`, and any guarded transfers its `exceeded` chains make in turn.
    fn transfer(
        &mut self,
        root: usize,
        mut target: Name,
        mut resets: Vec<usize>,
    ) -> Result<Next, Halt> {
        loop {
            self.tick()?;
            let view = self.view;
            let at = view.index(&target)?;
            let from = &view.sites[root].name;
            let guard = view.sites[at]
                .guards
                .iter()
                .find(|guard| guard.from == *from)
                .ok_or_else(|| SimError::Unguarded {
                    target: target.clone(),
                    from: from.clone(),
                })?;
            let counter = guard.counter;
            if self.counters[counter] < guard.max {
                for reset in resets {
                    self.counters[reset] = 0;
                    self.event(EventKind::ResetApplied(reset));
                }
                self.counters[counter] += 1;
                self.transfers[counter] += 1;
                self.event(EventKind::TransferAhead(counter));
                return Ok(Next::At(at));
            }
            self.event(EventKind::TransferCancelled(counter));
            let held = resets;
            let ended = self.route(&guard.exceeded)?;
            let next = match ended {
                None | Some((Control::Skip, _)) => Next::At(root + 1),
                Some((Control::DoStep, _)) => {
                    for &reset in &held {
                        self.counters[reset] = 0;
                    }
                    self.event(EventKind::HeldApplied(held));
                    self.event(EventKind::DoStep(target.clone()));
                    return Ok(Next::At(at));
                }
                Some((Control::Restart(next), next_resets)) => {
                    self.drop_held(held);
                    // The `exceeded` chain's root is the `from` site, which is `root` already.
                    target = next;
                    resets = next_resets;
                    continue;
                }
                Some((Control::SkipTo(next), _)) => Next::At(view.index(&next)?),
                Some((Control::Exit(outcome), _)) => Next::End(Ending::Exit(outcome)),
                Some((Control::Stop, _)) => Next::End(Ending::Stop),
                Some((Control::Rematch, _)) => Next::End(Ending::Rematch),
            };
            self.drop_held(held);
            return Ok(next);
        }
    }

    /// Runs the call list from its first site.
    fn run(&mut self) -> Result<Ending, Halt> {
        let mut at = 0;
        loop {
            let view = self.view;
            let Some(site) = view.sites.get(at) else {
                return Ok(Ending::Done);
            };
            at = match self.call(&site.call)? {
                None => at + 1,
                Some((control, resets)) => match self.control(at, control, resets)? {
                    Next::At(next) => next,
                    Next::End(ending) => return Ok(ending),
                },
            };
        }
    }
}

/// Runs `view` under `script`, stopping with [`Ending::StepLimit`] after `step_limit` calls and
/// transfers.
pub fn simulate(view: &FrameView, script: &Script, step_limit: usize) -> Result<Run, SimError> {
    let mut sim = Sim {
        view,
        script,
        counters: vec![0; view.counters.len()],
        transfers: vec![0; view.counters.len()],
        visits: BTreeMap::new(),
        trace: Vec::new(),
        steps: 0,
        limit: step_limit,
    };
    let ending = match sim.run() {
        Ok(ending) => ending,
        Err(Halt::Limit) => Ending::StepLimit,
        Err(Halt::Fail(error)) => return Err(error),
    };
    Ok(Run {
        ending,
        transfers: sim.transfers,
        counters: sim.counters,
        trace: sim.trace,
    })
}
