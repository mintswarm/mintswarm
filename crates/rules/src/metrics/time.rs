//! The time figures: blocked, waiting to start, pipeline time and its parts, and the tree
//! roll-up, each a mean in seconds over landed items or trees.
//!
//! - An item's creation is its root's start and its landing its root's end, which the writers
//!   set at the PR merge for an implementation issue and at the decomposition approval for a
//!   design or plan issue. A blocker ends at its root's end, landed or closed.
//! - A link is in place when the last `link_changed` for its item, kind and target, in time
//!   order, is `added`; it is followed from the item that carries it.
//! - Journalled `wait` spans of kind `blocked` and `to_start` are never read: blocked and
//!   waiting to start come from links, roots and `picked_up` facts alone.
//! - The `picked_up` fact is the item's first dispatch.

use std::collections::{BTreeMap, HashMap, HashSet};

use mintswarm_domain::facts::catalogue::{LinkKind, LinkOp, WaitKind};
use mintswarm_domain::facts::ids::ItemKey;
use mintswarm_domain::facts::{Fact, RootFact, kinds};

use super::figure::{Contribution, MISSING_KEY, NO_PICKUP, NO_ROOT, Shape};
use super::items::{Status, items};
use super::window::Attribution;
use super::{Definition, Ledger, landed_roots, stage_runs};

/// Nanoseconds as seconds.
fn seconds(nanos: u64) -> f64 {
    nanos as f64 / 1e9
}

/// A link from one item to another, as its `link_changed` facts leave it.
struct Link<'a> {
    target: &'a ItemKey,
    /// When it was removed, when its last change removed it.
    removed: Option<u64>,
    /// Its `link_changed` facts.
    facts: Vec<&'a Fact>,
}

/// One `link_changed` of a link: its fact, its attributes and its time.
type Change<'a> = (&'a Fact, &'a kinds::LinkChanged, u64);

/// The links of `kind` in `ledger`, by the item that carries them, each list in target order.
fn links(ledger: &Ledger, kind: LinkKind) -> HashMap<&ItemKey, Vec<Link<'_>>> {
    let mut changes: BTreeMap<(&ItemKey, &ItemKey), Vec<Change<'_>>> = BTreeMap::new();
    for fact in ledger.facts() {
        if let Fact::LinkChanged(log) = fact
            && log.attributes.linked.kind == kind
        {
            changes
                .entry((log.item.key(), &log.attributes.target))
                .or_default()
                .push((fact, &log.attributes, log.time));
        }
    }
    let mut out: HashMap<&ItemKey, Vec<Link<'_>>> = HashMap::new();
    for ((carrier, target), mut list) in changes {
        list.sort_by_key(|(_, _, time)| *time);
        let removed = list
            .last()
            .and_then(|(_, change, time)| (change.op == LinkOp::Removed).then_some(*time));
        out.entry(carrier).or_default().push(Link {
            target,
            removed,
            facts: list.into_iter().map(|(fact, _, _)| fact).collect(),
        });
    }
    out
}

/// The targets of the links in `list` that are in place.
fn in_place<'a, 'b>(list: Option<&'b Vec<Link<'a>>>) -> impl Iterator<Item = &'a ItemKey> + 'b {
    list.into_iter()
        .flatten()
        .filter(|link| link.removed.is_none())
        .map(|link| link.target)
}

/// Whether `ledger` holds a `link_changed` of `kind`.
fn any_link(ledger: &Ledger, kind: LinkKind) -> bool {
    ledger
        .facts()
        .iter()
        .any(|fact| matches!(fact, Fact::LinkChanged(log) if log.attributes.linked.kind == kind))
}

/// Whether `ledger` holds a `picked_up`.
fn any_pickup(ledger: &Ledger) -> bool {
    ledger
        .facts()
        .iter()
        .any(|fact| matches!(fact, Fact::PickedUp(_)))
}

/// Every item root of `ledger`, by item.
fn roots(ledger: &Ledger) -> HashMap<&ItemKey, (&Fact, &RootFact<kinds::ItemRoot>)> {
    ledger
        .facts()
        .iter()
        .filter_map(|fact| match fact {
            Fact::ItemRoot(root) => Some((root.item.key(), (fact, root))),
            _ => None,
        })
        .collect()
}

/// Every `picked_up` of `ledger`, by item.
fn pickups(ledger: &Ledger) -> HashMap<&ItemKey, &Fact> {
    ledger
        .facts()
        .iter()
        .filter(|fact| matches!(fact, Fact::PickedUp(_)))
        .map(|fact| (fact.item().key(), fact))
        .collect()
}

/// What an item's blockers come to: when the last stopped blocking it, never before
/// `creation`, with the facts that rest on, or `no_root` for a blocker still linked that has
/// no root.
fn unblocked<'a>(
    key: &ItemKey,
    creation: u64,
    blockers: &HashMap<&ItemKey, Vec<Link<'a>>>,
    roots: &HashMap<&ItemKey, (&'a Fact, &'a RootFact<kinds::ItemRoot>)>,
) -> (Result<u64, &'static str>, Vec<&'a Fact>) {
    let mut latest = Ok(creation);
    let mut also = Vec::new();
    for link in blockers.get(key).into_iter().flatten() {
        also.extend(link.facts.iter().copied());
        let root = roots.get(link.target);
        if let Some((fact, _)) = root {
            also.push(*fact);
        }
        let end = match (root.map(|(_, r)| r.end), link.removed) {
            (Some(end), Some(removed)) => Ok(end.min(removed)),
            (Some(end), None) => Ok(end),
            (None, Some(removed)) => Ok(removed),
            (None, None) => Err(NO_ROOT),
        };
        latest = match (latest, end) {
            (Ok(a), Ok(b)) => Ok(a.max(b)),
            (Err(gap), _) | (_, Err(gap)) => Err(gap),
        };
    }
    (latest, also)
}

/// `blocked`: how long a landed item waited on its blockers.
///
/// - **Definition:** the mean, over the landed items, of the time from the item's creation,
///   its root's start, to the latest end of its blockers, at least 0 and 0 with none. A
///   blocker is the target of a `link_changed` of kind `blocked_by` from the item; it blocks
///   until its root's end, landed or closed, or until the link's removal when that is earlier.
///   A blocker still linked without a root leaves the item unknown, with the gap `no_root`.
/// - **Numerator:** the sum of those times, in seconds.
/// - **Denominator:** the landed items.
/// - **Attribution:** each item at its landing, its root's end.
/// - **Window:** items that landed in the window, by item, stage or week.
/// - **Source facts:** `item_root` spans and `link_changed` logs; recorded once the ledger
///   holds a `link_changed` of kind `blocked_by`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Blocked;

impl Definition for Blocked {
    fn name(&self) -> String {
        "blocked".to_owned()
    }

    fn attribution(&self) -> Attribution {
        Attribution::Landing
    }

    fn shape(&self) -> Shape {
        Shape::Ratio
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        any_link(ledger, LinkKind::BlockedBy)
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        let blockers = links(ledger, LinkKind::BlockedBy);
        let roots = roots(ledger);
        landed_roots(ledger)
            .into_iter()
            .map(|(fact, root)| {
                let (end, also) = unblocked(root.item.key(), root.start, &blockers, &roots);
                Contribution {
                    also,
                    ..Contribution::one(fact, end.map(|end| seconds(end - root.start)))
                }
            })
            .collect()
    }
}

/// `waiting_to_start`: how long a landed item waited, once unblocked, to be picked up.
///
/// - **Definition:** the mean, over the landed items, of the time from the later of the item's
///   creation and the end of its last blocker, as `blocked` reads them, to its `picked_up`, at
///   least 0. An item without a `picked_up` is unknown, with the gap `no_pickup`, and one with
///   a rootless blocker still linked, with the gap `no_root`.
/// - **Numerator:** the sum of those times, in seconds.
/// - **Denominator:** the landed items.
/// - **Attribution:** each item at its landing, its root's end.
/// - **Window:** items that landed in the window, by item, stage or week.
/// - **Source facts:** `item_root` spans, and `link_changed` and `picked_up` logs; recorded once
///   the ledger holds any `picked_up`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaitingToStart;

impl Definition for WaitingToStart {
    fn name(&self) -> String {
        "waiting_to_start".to_owned()
    }

    fn attribution(&self) -> Attribution {
        Attribution::Landing
    }

    fn shape(&self) -> Shape {
        Shape::Ratio
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        any_pickup(ledger)
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        let blockers = links(ledger, LinkKind::BlockedBy);
        let roots = roots(ledger);
        let pickups = pickups(ledger);
        landed_roots(ledger)
            .into_iter()
            .map(|(fact, root)| {
                let key = root.item.key();
                let (start, mut also) = unblocked(key, root.start, &blockers, &roots);
                let pickup = pickups.get(key).copied();
                also.extend(pickup);
                let numerator = match pickup {
                    None => Err(NO_PICKUP),
                    Some(pickup) => {
                        start.map(|start| seconds(pickup.instant().saturating_sub(start)))
                    }
                };
                Contribution {
                    also,
                    ..Contribution::one(fact, numerator)
                }
            })
            .collect()
    }
}

/// A part of pipeline time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// The whole, from `picked_up` to landing.
    Whole,
    /// Stages running.
    Running,
    /// Waiting on a human, outside runs.
    HumanWait,
    /// Waiting for a runner, outside runs and human waits.
    RunnerWait,
    /// The rest.
    Other,
}

impl Part {
    fn suffix(self) -> &'static str {
        match self {
            Part::Whole => "",
            Part::Running => "_running",
            Part::HumanWait => "_human_wait",
            Part::RunnerWait => "_runner_wait",
            Part::Other => "_other",
        }
    }
}

/// Spans as sorted, disjoint, non-empty half-open intervals of Unix nanoseconds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Spans(Vec<(u64, u64)>);

impl Spans {
    /// The union of `spans`, each clipped to `from..to`.
    fn union(spans: impl IntoIterator<Item = (u64, u64)>, from: u64, to: u64) -> Self {
        let mut all: Vec<(u64, u64)> = spans
            .into_iter()
            .map(|(start, end)| (start.max(from), end.min(to)))
            .filter(|(start, end)| start < end)
            .collect();
        all.sort_unstable();
        let mut out: Vec<(u64, u64)> = Vec::new();
        for (start, end) in all {
            match out.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => out.push((start, end)),
            }
        }
        Spans(out)
    }

    /// These spans less `other`.
    fn minus(&self, other: &Spans) -> Self {
        let mut out = Vec::new();
        for &(start, end) in &self.0 {
            let mut from = start;
            for &(cut_start, cut_end) in &other.0 {
                if cut_end <= from || cut_start >= end {
                    continue;
                }
                if cut_start > from {
                    out.push((from, cut_start));
                }
                from = from.max(cut_end);
            }
            if from < end {
                out.push((from, end));
            }
        }
        Spans(out)
    }

    /// The union of these spans and `other`.
    fn and(&self, other: &Spans) -> Self {
        let (from, to) = (0, u64::MAX);
        Spans::union(self.0.iter().chain(&other.0).copied(), from, to)
    }

    /// Their total length, in nanoseconds.
    fn length(&self) -> u64 {
        self.0.iter().map(|(start, end)| end - start).sum()
    }
}

/// `pipeline_time`, `pipeline_time_running`, `pipeline_time_human_wait`,
/// `pipeline_time_runner_wait`, `pipeline_time_other`: how long a landed item took from its
/// first dispatch to its landing, and the disjoint parts of that time.
///
/// - **Definition:** the mean, over the landed items, of the time from the item's `picked_up`
///   to its landing, or of one part of it, every part clipped to that interval. Running is the
///   union of the item's `stage_run` spans; waiting on a human is the union of its `wait` spans
///   of kind `human`, less running; waiting for a runner is the union of each run's
///   `mintswarm.run.queued_at` to its start, less running and waiting on a human; other is the
///   whole less the three parts, so the four add up to the whole. An item without a
///   `picked_up` is unknown, with the gap `no_pickup`; one with a run lacking `queued_at`
///   leaves waiting for a runner and other unknown, with the gap `missing_key`.
/// - **Numerator:** the sum of those times, in seconds.
/// - **Denominator:** the landed items.
/// - **Attribution:** each item at its landing, its root's end.
/// - **Window:** items that landed in the window, by item, stage or week.
/// - **Source facts:** `item_root`, `stage_run` and `wait` spans and `picked_up` logs;
///   recorded once the ledger holds any `picked_up`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PipelineTime(pub Part);

impl Definition for PipelineTime {
    fn name(&self) -> String {
        format!("pipeline_time{}", self.0.suffix())
    }

    fn attribution(&self) -> Attribution {
        Attribution::Landing
    }

    fn shape(&self) -> Shape {
        Shape::Ratio
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        any_pickup(ledger)
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        let pickups = pickups(ledger);
        let mut runs: HashMap<&ItemKey, Vec<&Fact>> = HashMap::new();
        for (fact, run) in stage_runs(ledger) {
            runs.entry(run.item.key()).or_default().push(fact);
        }
        let mut waits: HashMap<&ItemKey, Vec<&Fact>> = HashMap::new();
        for fact in ledger.facts() {
            if let Fact::Wait(wait) = fact
                && wait.attributes.wait.kind == WaitKind::Human
            {
                waits.entry(wait.item.key()).or_default().push(fact);
            }
        }
        landed_roots(ledger)
            .into_iter()
            .map(|(fact, root)| {
                let key = root.item.key();
                let Some(pickup) = pickups.get(key).copied() else {
                    return Contribution::one(fact, Err(NO_PICKUP));
                };
                let runs = runs.get(key).cloned().unwrap_or_default();
                let waits = waits.get(key).cloned().unwrap_or_default();
                let numerator = self.part(pickup.instant(), root.end, &runs, &waits);
                let mut also = vec![pickup];
                also.extend(runs);
                also.extend(waits);
                Contribution {
                    also,
                    ..Contribution::one(fact, numerator.map(seconds))
                }
            })
            .collect()
    }
}

impl PipelineTime {
    /// The part's length in nanoseconds from `from` to `to`, given the item's runs and human
    /// waits.
    fn part(
        self,
        from: u64,
        to: u64,
        runs: &[&Fact],
        waits: &[&Fact],
    ) -> Result<u64, &'static str> {
        let whole = to.saturating_sub(from);
        let spans = |fact: &&Fact| match fact {
            Fact::StageRun(run) => Some((run.start, run.end)),
            Fact::Wait(wait) => Some((wait.start, wait.end)),
            _ => None,
        };
        let running = Spans::union(runs.iter().filter_map(spans), from, to);
        let human = Spans::union(waits.iter().filter_map(spans), from, to).minus(&running);
        let queued: Option<Vec<(u64, u64)>> = runs
            .iter()
            .filter_map(|fact| match fact {
                Fact::StageRun(run) => Some(run.attributes.queued_at.map(|at| (at, run.start))),
                _ => None,
            })
            .collect();
        let runner = queued
            .map(|queued| Spans::union(queued, from, to).minus(&running.and(&human)))
            .ok_or(MISSING_KEY);
        match self.0 {
            Part::Whole => Ok(whole),
            Part::Running => Ok(running.length()),
            Part::HumanWait => Ok(human.length()),
            Part::RunnerWait => runner.map(|r| r.length()),
            Part::Other => {
                runner.map(|r| whole.saturating_sub(running.length() + human.length() + r.length()))
            }
        }
    }
}

/// `tree_time`: how long a tree of items took, from its root's first dispatch to the last
/// landing in it.
///
/// - **Definition:** the mean, over the trees whose items have all landed, of the time from
///   the tree root's `picked_up` to the latest landing in the tree. A tree root is an item
///   with a `sub_issue` link in place that is no other item's `sub_issue` target; its tree is
///   every item reached from it through `sub_issue` and `blocked_by` links in place, followed
///   from the item that carries each. A tree with an item in flight or closed gives nothing,
///   and one whose root has no `picked_up` is unknown, with the gap `no_pickup`.
/// - **Numerator:** the sum of those times, in seconds.
/// - **Denominator:** the trees.
/// - **Attribution:** each tree at its last landing, grouped under its root item.
/// - **Window:** trees whose last item landed in the window, by item, stage or week.
/// - **Source facts:** `item_root` spans and `link_changed` and `picked_up` logs; recorded once
///   the ledger holds a `link_changed` of kind `sub_issue`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TreeTime;

impl Definition for TreeTime {
    fn name(&self) -> String {
        "tree_time".to_owned()
    }

    fn attribution(&self) -> Attribution {
        Attribution::TreeLanding
    }

    fn shape(&self) -> Shape {
        Shape::Ratio
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        any_link(ledger, LinkKind::SubIssue)
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        let children = links(ledger, LinkKind::SubIssue);
        let blockers = links(ledger, LinkKind::BlockedBy);
        let targets: HashSet<&ItemKey> = children
            .values()
            .flat_map(|list| in_place(Some(list)))
            .collect();
        let statuses: HashMap<ItemKey, Status> = items(ledger).into_iter().collect();
        let roots = roots(ledger);
        let pickups = pickups(ledger);
        let mut out = Vec::new();
        for key in ledger.items() {
            if targets.contains(key) || in_place(children.get(key)).next().is_none() {
                continue;
            }
            let mut seen = HashSet::from([key]);
            let mut queue = vec![key];
            let mut tree = Vec::new();
            while let Some(at) = queue.pop() {
                tree.push(at);
                for next in in_place(children.get(at)).chain(in_place(blockers.get(at))) {
                    if seen.insert(next) {
                        queue.push(next);
                    }
                }
            }
            let landings: Option<Vec<u64>> = tree
                .iter()
                .map(|item| match statuses.get(*item) {
                    Some(Status::Landed { at }) => Some(*at),
                    _ => None,
                })
                .collect();
            let (Some(landings), Some((root, _))) = (landings, roots.get(key)) else {
                continue;
            };
            let last = landings.into_iter().max().unwrap_or_default();
            let pickup = pickups.get(key).copied();
            let numerator = pickup
                .map(|pickup| seconds(last.saturating_sub(pickup.instant())))
                .ok_or(NO_PICKUP);
            let mut also: Vec<&Fact> = tree[1..]
                .iter()
                .filter_map(|item| roots.get(item).map(|(fact, _)| *fact))
                .collect();
            also.extend(pickup);
            out.push(Contribution {
                also,
                at: Some(last),
                ..Contribution::one(root, numerator)
            });
        }
        out
    }
}
