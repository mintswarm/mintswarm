//! The occurrence walk of phase 4: every call of the expanded call-path table, with what it calls
//! and the frame its artefact references and `$in.<name>` read.
//!
//! It visits, pipeline by pipeline, each row of [`CallTable`](super::CallTable), the calls of its
//! call site's chains and of its action instance's own chains, built-in calls included, which
//! phase 3 does not hold, the held calls and the sites of a held sequence, and the calls of the
//! trigger's `limit.exceeded` chain. A namespace call in a chain, a built-in chain call's own
//! chains included, is the held call of its holder with the same path and site, which phase 3
//! expanded in place.
//!
//! The frames:
//!
//! - a row, and the calls of its site's chains, read the enclosing call list: the pipeline's
//!   calls with no inputs, or the parent sequence instance's calls and inputs;
//! - the calls in a built-in chain call's own chains read the frame of that built-in call;
//! - a held call's site reads its holder's frame, and its instance's own chains and call list
//!   read the instance's frame, wherever the call is held;
//! - an action instance's own chains read the action's inputs and, for a sequence, its own call
//!   list;
//! - the sites of a held sequence call read that held instance's call list and inputs;
//! - a call phase 3 cut, which closes a cycle of the invocation graph and so occurs only in
//!   definitions that phase 6 refuses, is checked against its definition, in its holder's frame,
//!   and its own chains and call list are not walked again;
//! - a trigger's `limit.exceeded` call has an empty frame.
//!
//! Each occurrence also carries its reach and its limit level, which phase 5 reads:
//!
//! - a row is [`Reach::Ordinary`]; the calls of a site's `rounds` `exceeded` chains are
//!   [`Reach::Exceeded`]; the calls of every other chain, of a built-in chain call's chains and of
//!   an action instance's own chains take their holder's reach; the sites of a held sequence's
//!   call list, a frame of their own, are [`Reach::Ordinary`] again;
//! - a row is [`LimitLevel::Outside`]; the calls of a trigger's `limit.exceeded` chain are
//!   [`LimitLevel::Chain`], which the calls of their chains and of their own chains keep; the
//!   sites of a held sequence's call list under [`LimitLevel::Chain`] or [`LimitLevel::Sequence`]
//!   are [`LimitLevel::Sequence`], which everything below them keeps.
//!
//! And its enclosing state and its place, which phase 10 reads:
//!
//! - a pipeline's rows and its limit chain's calls start with the pipeline's `state`; the sites of
//!   a sequence instance's call list take the instance's `state`, else the state around it; every
//!   other occurrence keeps its holder's, so a sequence's own chains keep the state around its
//!   call;
//! - its holder is the occurrence whose call list or chains hold it, `None` for a pipeline's rows
//!   and limit chain, with the [`Slot`] it sits in there and its index in that call list or chain.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::driver::{Ir, Namespace};
use super::expand::ExpandedCall;
use super::resolve::child_path;
use super::{EntryCategory, EntryRef, SourceFile};
use crate::pipeline::action::{Action, ActionImpl, InputDecl, StatusKey, WorkState};
use crate::pipeline::builtins::{self, BuiltinSignature};
use crate::pipeline::call::{CallSite, Chain, ChainEntry};
use crate::pipeline::refs::CallPath;
use crate::pipeline::scalar::Name;

/// Whether an occurrence is reached from a `rounds` entry's `exceeded` chain in its frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reach {
    /// Not reached from an `exceeded` chain.
    Ordinary,
    /// In an `exceeded` chain, or below one through call-site chains, built-in chain calls and
    /// the own chains of called actions.
    Exceeded,
}

/// Where an occurrence sits relative to a trigger's `limit.exceeded` chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitLevel {
    /// Not under a limit chain.
    Outside,
    /// In a limit chain, or below it through call-site chains, built-in chain calls and the own
    /// chains of called actions.
    Chain,
    /// In the call list of a sequence called from a limit chain, or below it, at any depth.
    Sequence,
}

/// Where an occurrence sits in its holder: the call list or the chain that holds it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Slot {
    /// A call list: a pipeline's, or a sequence instance's.
    CallList,
    /// The call site's outcome chain under an outcome or `default`.
    SiteOutcome(Name),
    /// The call site's `on_status` handler of a status.
    SiteStatus(StatusKey),
    /// The call site's `before` hook.
    SiteBefore,
    /// The call site's `after` hook.
    SiteAfter,
    /// The `exceeded` chain of the call site's `rounds` entry at an index.
    Rounds(usize),
    /// The `then` chain of the call site's `timeouts` step at an index.
    Timeout(usize),
    /// The called action's own outcome chain under an outcome or `default`.
    ActionOutcome(Name),
    /// The called action's own `on_status` handler of a status.
    ActionStatus(StatusKey),
    /// The called action's `before` hook.
    ActionBefore,
    /// The called action's `after` hook.
    ActionAfter,
    /// The called action's `rewind` chain.
    Rewind,
    /// A trigger's `limit.exceeded` chain.
    Limit,
}

impl Slot {
    /// The reach of a call in this slot of a holder reached as `holder`: an `exceeded` chain's
    /// calls are reached from it, a call list is a frame of its own, and every other chain keeps
    /// its holder's reach.
    pub(super) fn reach(&self, holder: Reach) -> Reach {
        match self {
            Slot::Rounds(_) => Reach::Exceeded,
            Slot::CallList => Reach::Ordinary,
            Slot::SiteOutcome(_)
            | Slot::SiteStatus(_)
            | Slot::SiteBefore
            | Slot::SiteAfter
            | Slot::Timeout(_)
            | Slot::ActionOutcome(_)
            | Slot::ActionStatus(_)
            | Slot::ActionBefore
            | Slot::ActionAfter
            | Slot::Rewind
            | Slot::Limit => holder,
        }
    }
}

/// The chains `site` holds, each with its slot, in the walk's order.
pub(super) fn site_slots(site: &CallSite) -> impl Iterator<Item = (Slot, &Chain)> {
    let outcomes = site
        .outcome
        .iter()
        .map(|(key, chain)| (Slot::SiteOutcome(key.clone()), chain));
    let statuses = site
        .on_status
        .iter()
        .map(|(status, chain)| (Slot::SiteStatus(*status), chain));
    let rounds = site
        .rounds
        .iter()
        .enumerate()
        .map(|(at, rounds)| (Slot::Rounds(at), &rounds.exceeded));
    let timeouts = site
        .timeouts
        .iter()
        .enumerate()
        .map(|(at, step)| (Slot::Timeout(at), &step.then));
    outcomes
        .chain(statuses)
        .chain(rounds)
        .chain(timeouts)
        .chain([
            (Slot::SiteBefore, &site.before),
            (Slot::SiteAfter, &site.after),
        ])
}

/// The chains `action` itself holds, each with its slot, in the walk's order; a sequence's call
/// list is no chain.
pub(super) fn action_slots(action: &Action) -> impl Iterator<Item = (Slot, &Chain)> {
    let outcomes = action
        .outcome
        .iter()
        .map(|(key, chain)| (Slot::ActionOutcome(key.clone()), chain));
    let statuses = action
        .on_status
        .iter()
        .map(|(status, chain)| (Slot::ActionStatus(*status), chain));
    outcomes.chain(statuses).chain([
        (Slot::ActionBefore, &action.before),
        (Slot::ActionAfter, &action.after),
        (Slot::Rewind, &action.rewind),
    ])
}

/// Where an occurrence is held: its holder's index in the walk's output, the slot and its index
/// there.
#[derive(Debug, Clone)]
struct Spot {
    holder: Option<usize>,
    slot: Slot,
    link: usize,
}

/// The reach, limit level and enclosing state of an occurrence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Tags {
    reach: Reach,
    limit: LimitLevel,
    state: Option<WorkState>,
}

impl Tags {
    /// The tags of a row of a pipeline's call list, in a pipeline of `state`.
    fn row(state: Option<WorkState>) -> Tags {
        Tags {
            reach: Reach::Ordinary,
            limit: LimitLevel::Outside,
            state,
        }
    }

    /// The tags of the sites of a held sequence's call list, the sequence's own `state` given.
    fn call_list(self, state: Option<WorkState>) -> Tags {
        let limit = match self.limit {
            LimitLevel::Outside => LimitLevel::Outside,
            LimitLevel::Chain | LimitLevel::Sequence => LimitLevel::Sequence,
        };
        Tags {
            reach: Reach::Ordinary,
            limit,
            state: state.or(self.state),
        }
    }
}

/// What an occurrence calls.
#[derive(Debug, Clone, Copy)]
pub(super) enum Called<'a> {
    /// A built-in action, with its signature.
    Builtin(&'static BuiltinSignature),
    /// A namespace action, substituted with the call site's values.
    Instance(&'a Action),
    /// A namespace action phase 3 did not expand at this call, by its definition.
    Definition(&'a Action),
    /// A name that is neither, which phase 2 has refused.
    Unknown,
}

impl<'a> Called<'a> {
    /// The namespace action called, instance or definition.
    pub(super) fn action(&self) -> Option<&'a Action> {
        match self {
            Called::Instance(action) | Called::Definition(action) => Some(action),
            Called::Builtin(_) | Called::Unknown => None,
        }
    }
}

/// The frame an occurrence's references read.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Frame<'a> {
    /// The call list artefact references name sites of.
    pub calls: &'a [CallSite],
    /// The inputs `$in.<name>` names; `None` where no inputs are declared.
    pub inputs: Option<&'a BTreeMap<Name, InputDecl>>,
}

impl<'a> Frame<'a> {
    /// The frame of an action's own chains, and of the sites of its call list.
    fn of(action: &'a Action) -> Frame<'a> {
        let calls = match &action.impl_ {
            ActionImpl::Sequence { calls } => calls.as_slice(),
            _ => &[],
        };
        Frame {
            calls,
            inputs: Some(&action.inputs),
        }
    }
}

/// One call of the table: where it is, what it calls, and its frame.
#[derive(Debug, Clone)]
pub(super) struct Occurrence<'a> {
    /// The pipeline whose table holds it.
    pub pipeline: &'a Name,
    /// Its absolute call path.
    pub path: CallPath,
    /// The file that holds the call site.
    pub file: &'a SourceFile,
    /// The pipeline or action that holds it.
    pub entry: EntryRef,
    /// The call site, substituted.
    pub site: &'a CallSite,
    /// What it calls.
    pub called: Called<'a>,
    /// The frame its references read.
    pub frame: Frame<'a>,
    /// Whether it is reached from an `exceeded` chain in its frame.
    pub reach: Reach,
    /// Where it sits relative to a trigger's limit chain.
    pub limit: LimitLevel,
    /// The state of the nearest enclosing sequence that declares one, up to the pipeline's.
    pub enclosing: Option<WorkState>,
    /// The index in the walk's output of the occurrence that holds it; `None` for a pipeline's
    /// rows and its limit chain's calls.
    pub holder: Option<usize>,
    /// Where its holder holds it.
    pub slot: Slot,
    /// Its index in that call list or chain.
    pub link: usize,
}

/// Every occurrence of `ir.table`, pipeline by pipeline.
pub(super) fn occurrences(ir: &Ir) -> Vec<Occurrence<'_>> {
    let mut walk = Walk {
        ir,
        found: Vec::new(),
    };
    for (name, defined) in &ir.namespace.pipelines {
        let pipeline = &defined.value;
        let root = CallPath(vec![name.clone()]);
        let frame = Frame {
            calls: &pipeline.calls,
            inputs: None,
        };
        let row = Tags::row(pipeline.state);
        for (link, site) in pipeline.calls.iter().enumerate() {
            if let Some(call) = ir.table.rows.get(&child_path(&root, site)) {
                let spot = Spot {
                    holder: None,
                    slot: Slot::CallList,
                    link,
                };
                walk.expanded(name, call, frame, row, spot);
            }
        }
        if let Some(limit) = &pipeline.trigger.limit {
            let held = ir.table.held.get(name).map_or(&[][..], Vec::as_slice);
            let entry = EntryRef::new(EntryCategory::Pipeline, name.as_str());
            let place = Place {
                pipeline: name,
                file: &defined.file,
                entry: &entry,
                prefix: &root,
            };
            let tags = Tags {
                limit: LimitLevel::Chain,
                ..row
            };
            let at = (None, Slot::Limit);
            walk.chain(&place, &limit.exceeded, at, held, Frame::default(), tags);
        }
    }
    walk.found
}

/// A call that the loader's walk finds, as the tests of the place lookup compare it.
#[cfg(feature = "test-fixtures")]
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WalkedCall {
    /// The pipeline whose table holds it.
    pub pipeline: Name,
    /// Its absolute call path.
    pub path: CallPath,
    /// The call site, substituted.
    pub site: CallSite,
    /// The called action's substituted instance; `None` for a built-in and for a call phase 3
    /// cut, which occurs only in definitions that phase 6 refuses.
    pub action: Option<Action>,
    /// Whether it is reached from an `exceeded` chain in its frame.
    pub reach: Reach,
    /// Where it sits relative to a trigger's limit chain.
    pub limit: LimitLevel,
    /// The index in the walk's output of the call that holds it; `None` for a pipeline's rows and
    /// its limit chain's calls.
    pub holder: Option<usize>,
    /// The call list or the chain that holds it.
    pub slot: Slot,
    /// Its index there.
    pub index: usize,
}

/// Every call that the loader's walk finds in `ir`, in its order.
#[cfg(feature = "test-fixtures")]
pub fn walked_calls(ir: &Ir) -> Vec<WalkedCall> {
    occurrences(ir)
        .into_iter()
        .map(|o| WalkedCall {
            pipeline: o.pipeline.clone(),
            path: o.path,
            site: o.site.clone(),
            action: match o.called {
                Called::Instance(action) => Some(action.clone()),
                Called::Builtin(_) | Called::Definition(_) | Called::Unknown => None,
            },
            reach: o.reach,
            limit: o.limit,
            holder: o.holder,
            slot: o.slot,
            index: o.link,
        })
        .collect()
}

/// Where a chain is: its pipeline, the file and entry that hold it, and its holder's path.
struct Place<'p, 'a> {
    pipeline: &'a Name,
    file: &'a SourceFile,
    entry: &'p EntryRef,
    prefix: &'p CallPath,
}

/// The walk: the IR and the occurrences found so far.
struct Walk<'a> {
    ir: &'a Ir,
    found: Vec<Occurrence<'a>>,
}

impl<'a> Walk<'a> {
    fn namespace(&self) -> &'a Namespace {
        &self.ir.namespace
    }

    /// Visits an expanded call, a row or a held call, at `spot` in `frame` with `tags`, and
    /// everything below it.
    fn expanded(
        &mut self,
        pipeline: &'a Name,
        call: &'a ExpandedCall,
        frame: Frame<'a>,
        tags: Tags,
        spot: Spot,
    ) {
        let called = match (&call.action, builtins::signature(call.site.call.as_str())) {
            (Some(instance), _) => Called::Instance(instance),
            (None, _) if self.namespace().actions.contains_key(&call.site.call) => {
                Called::Definition(&self.namespace().actions[&call.site.call].value)
            }
            (None, Some(signature)) => Called::Builtin(signature),
            (None, None) => Called::Unknown,
        };
        let index = self.found.len();
        self.found.push(Occurrence {
            pipeline,
            path: call.path.clone(),
            file: &call.file,
            entry: call.entry.clone(),
            site: &call.site,
            called,
            frame,
            reach: tags.reach,
            limit: tags.limit,
            enclosing: tags.state,
            holder: spot.holder,
            slot: spot.slot,
            link: spot.link,
        });
        if matches!(called, Called::Definition(_)) {
            return;
        }
        let place = Place {
            pipeline,
            file: &call.file,
            entry: &call.entry,
            prefix: &call.path,
        };
        self.site(&place, &call.site, index, &call.held, frame, tags);
        let Some(instance) = &call.action else {
            return;
        };
        let own = Frame::of(instance);
        let defined = &self.namespace().actions[&call.site.call];
        let own_entry = EntryRef::new(EntryCategory::Action, call.site.call.as_str());
        let own_place = Place {
            pipeline,
            file: &defined.file,
            entry: &own_entry,
            prefix: &call.path,
        };
        for (slot, chain) in action_slots(instance) {
            self.chain(
                &own_place,
                chain,
                (Some(index), slot),
                &call.held,
                own,
                tags,
            );
        }
        if let ActionImpl::Sequence { calls } = &instance.impl_ {
            let list = tags.call_list(instance.state);
            for (link, site) in calls.iter().enumerate() {
                let path = child_path(&call.path, site);
                let spot = Spot {
                    holder: Some(index),
                    slot: Slot::CallList,
                    link,
                };
                if let Some(expanded) = list_site(self.ir, call, &path, site) {
                    self.expanded(pipeline, expanded, own, list, spot);
                }
            }
        }
    }

    /// Visits the chains of `site`, the site of the occurrence at `holder`, at `place`, in
    /// `frame`, with that occurrence's `tags`.
    fn site(
        &mut self,
        place: &Place<'_, 'a>,
        site: &'a CallSite,
        holder: usize,
        held: &'a [ExpandedCall],
        frame: Frame<'a>,
        tags: Tags,
    ) {
        for (slot, chain) in site_slots(site) {
            self.chain(place, chain, (Some(holder), slot), held, frame, tags);
        }
    }

    /// Visits the calls of `chain`, held `at` its holder and slot, at `place`, in `frame`, with the
    /// holder's `tags` and the reach the slot gives: a namespace call as the held call of `held`
    /// with its path and site, a built-in call as it stands.
    fn chain(
        &mut self,
        place: &Place<'_, 'a>,
        chain: &'a Chain,
        at: (Option<usize>, Slot),
        held: &'a [ExpandedCall],
        frame: Frame<'a>,
        tags: Tags,
    ) {
        let (holder, slot) = at;
        let tags = Tags {
            reach: slot.reach(tags.reach),
            ..tags
        };
        for (link, entry) in chain.0.iter().enumerate() {
            let ChainEntry::Call(site) = entry else {
                continue;
            };
            let path = child_path(place.prefix, site);
            let spot = Spot {
                holder,
                slot: slot.clone(),
                link,
            };
            if let Some(call) = find(held, &path, site) {
                self.expanded(place.pipeline, call, frame, tags, spot);
                continue;
            }
            let called = match self.namespace().actions.get(&site.call) {
                Some(defined) => Called::Definition(&defined.value),
                None => match builtins::signature(site.call.as_str()) {
                    Some(signature) => Called::Builtin(signature),
                    None => Called::Unknown,
                },
            };
            let index = self.found.len();
            self.found.push(Occurrence {
                pipeline: place.pipeline,
                path: path.clone(),
                file: place.file,
                entry: place.entry.clone(),
                site,
                called,
                frame,
                reach: tags.reach,
                limit: tags.limit,
                enclosing: tags.state,
                holder: spot.holder,
                slot: spot.slot,
                link: spot.link,
            });
            if matches!(called, Called::Builtin(_)) {
                let below = Place {
                    prefix: &path,
                    ..*place
                };
                self.site(&below, site, index, held, frame, tags);
            }
        }
    }
}

/// The expanded call of `site`, at `path` in the call list of the sequence call `call`: a row of
/// the call-path table when `call` is itself a row, else one of the calls `call` holds. A row and
/// a chain call of different sequences can meet at one path, so a row is taken only for a row's
/// list, and only when its site is `site`; the held calls are searched otherwise.
pub(super) fn list_site<'a>(
    ir: &'a Ir,
    call: &'a ExpandedCall,
    path: &CallPath,
    site: &CallSite,
) -> Option<&'a ExpandedCall> {
    let is_row = ir
        .table
        .rows
        .get(&call.path)
        .is_some_and(|row| std::ptr::eq(row, call));
    is_row
        .then(|| ir.table.rows.get(path))
        .flatten()
        .filter(|row| row.site == *site)
        .or_else(|| find(&call.held, path, site))
}

/// The held call of `held` at `path` with the call site `site`.
fn find<'a>(
    held: &'a [ExpandedCall],
    path: &CallPath,
    site: &CallSite,
) -> Option<&'a ExpandedCall> {
    held.iter()
        .find(|call| call.path == *path && call.site == *site)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::pipeline::load::{DocumentSet, Driver, LoadContext, LoadInput, Phase};
    use crate::projection::LifecycleState;

    fn path(text: &str) -> CallPath {
        CallPath::parse(text).unwrap()
    }

    fn name(text: &str) -> Name {
        Name::parse(text).unwrap()
    }

    /// The IR of a one-document project holding `actions` and `pipelines`, through phase 3.
    fn ir(actions: Value, pipelines: Value) -> Ir {
        let document = json!({
            "version": 1,
            "agents": { "g": {} },
            "artefacts": { "plan": {} },
            "actions": actions,
            "pipelines": pipelines,
        });
        let project = DocumentSet {
            documents: vec![("pipelines/a.yaml".to_owned(), document)],
            listing: [("pipelines/a.yaml".to_owned(), "0".repeat(64))].into(),
            contents: Default::default(),
        };
        let input = LoadInput {
            project,
            packs: Vec::new(),
        };
        Driver::through(Phase::EXPAND)
            .run(input, &LoadContext::default())
            .unwrap_or_else(|failure| panic!("{failure}"))
    }

    /// The occurrence at `at`, the only one there.
    fn at<'a>(found: &'a [Occurrence<'a>], at: &str) -> &'a Occurrence<'a> {
        let matching: Vec<_> = found.iter().filter(|o| o.path == path(at)).collect();
        assert_eq!(matching.len(), 1, "{at}: {found:#?}");
        matching[0]
    }

    /// The names of the call sites of a frame's call list.
    fn calls(frame: &Frame<'_>) -> Vec<String> {
        frame
            .calls
            .iter()
            .map(|site| site.call.to_string())
            .collect()
    }

    /// The input names of a frame, `None` when it has no inputs.
    fn inputs(frame: &Frame<'_>) -> Option<Vec<String>> {
        frame
            .inputs
            .map(|inputs| inputs.keys().map(ToString::to_string).collect())
    }

    fn worker() -> Value {
        json!({ "impl": { "kind": "agent", "agent": "g" } })
    }

    #[test]
    fn each_occurrence_gets_its_frame() {
        let mut inner = json!({
            "impl": { "kind": "sequence", "calls": [
                { "call": "w", "after": [{ "call": "publish", "with": { "artefact": "w:out" } }] },
            ] },
            "inputs": { "source": "plan" },
        });
        inner["after"] = json!([{ "call": "post_comment", "with": { "body": "$in.source" } }]);
        let mut loops = json!({
            "impl": { "kind": "sequence", "calls": [{ "call": "w", "as": "again" }] },
            "inputs": { "seed": "plan" },
        });
        loops["before"] = json!([{ "call": "loops" }]);
        let actions = json!({
            "w": worker(),
            "inner": inner,
            "loops": loops,
            "holder": {
                "impl": { "kind": "agent", "agent": "g" },
                "after": [{ "call": "inner" }],
            },
        });
        let limited = json!({
            "issue": { "type": "Task" },
            "limit": { "per": "pr", "group": "g", "max": 1, "exceeded": ["escalate", "w"] },
        });
        let pipelines = json!({
            "p": {
                "trigger": limited,
                "calls": [
                    { "call": "inner" },
                    { "call": "holder" },
                    { "call": "loops" },
                ],
            },
        });
        let ir = ir(actions, pipelines);
        let found = occurrences(&ir);

        // A row of the pipeline: the pipeline's calls, no inputs.
        let row = at(&found, "p/inner");
        assert!(matches!(row.called, Called::Instance(_)));
        assert_eq!(calls(&row.frame), ["inner", "holder", "loops"]);
        assert_eq!(inputs(&row.frame), None);

        // A row of a sequence, and a built-in in its site's chain: the sequence's frame.
        for below in ["p/inner/w", "p/inner/w/publish"] {
            let found = at(&found, below);
            assert_eq!(calls(&found.frame), ["w"], "{below}");
            assert_eq!(inputs(&found.frame), Some(vec!["source".to_owned()]));
        }
        assert!(matches!(
            at(&found, "p/inner/w/publish").called,
            Called::Builtin(_)
        ));

        // A built-in in the action's own chain: the action's own frame.
        let hook = at(&found, "p/inner/post_comment");
        assert_eq!(inputs(&hook.frame), Some(vec!["source".to_owned()]));
        assert_eq!(hook.entry.name, "inner");

        // A held sequence and its sites: the held instance's frame.
        let held = at(&found, "p/holder/inner");
        assert!(matches!(held.called, Called::Instance(_)));
        assert_eq!(inputs(&held.frame), Some(Vec::new()), "holder's own chain");
        let held_site = at(&found, "p/holder/inner/w");
        assert_eq!(calls(&held_site.frame), ["w"]);
        assert_eq!(inputs(&held_site.frame), Some(vec!["source".to_owned()]));

        // A cut call: its definition, in its holder's frame, nothing below it walked again.
        let cut = at(&found, "p/loops/loops");
        assert!(matches!(cut.called, Called::Definition(_)));
        assert_eq!(inputs(&cut.frame), Some(vec!["seed".to_owned()]));
        assert!(!found.iter().any(|o| o.path == path("p/loops/loops/again")));

        // The trigger's `limit.exceeded` calls: an empty frame, built-in and namespace alike.
        for trigger_call in ["p/escalate", "p/w"] {
            let found = at(&found, trigger_call);
            assert!(found.frame.calls.is_empty(), "{trigger_call}");
            assert_eq!(inputs(&found.frame), None, "{trigger_call}");
        }
        assert!(found.iter().all(|o| o.pipeline == &name("p")));
    }

    #[test]
    fn each_occurrence_records_its_enclosing_state_and_its_holder() {
        let mut inner = json!({
            "impl": { "kind": "sequence", "calls": [
                { "call": "w", "after": ["post_comment"] },
            ] },
            "state": "implementing",
        });
        inner["after"] = json!(["post_comment"]);
        let actions = json!({
            "w": worker(),
            "inner": inner,
            "outer": { "impl": { "kind": "sequence", "calls": [{ "call": "inner" }, { "call": "w" }] } },
        });
        let pipelines = json!({
            "p": {
                "trigger": { "issue": { "type": "Task" } },
                "state": "planning",
                "calls": [
                    { "call": "outer" },
                    { "call": "w", "outcome": { "done": ["escalate"] } },
                ],
            },
        });
        let ir = ir(actions, pipelines);
        let found = occurrences(&ir);
        let index = |at_path: &str| {
            found
                .iter()
                .position(|o| o.path == path(at_path))
                .unwrap_or_else(|| panic!("{at_path}"))
        };
        let state = |name: &str| WorkState::new(LifecycleState::from_name(name).unwrap()).ok();
        let place = |at_path: &str| {
            let o = at(&found, at_path);
            (o.enclosing, o.holder, o.slot.clone(), o.link)
        };

        assert_eq!(
            place("p/outer"),
            (state("planning"), None, Slot::CallList, 0)
        );
        assert_eq!(
            place("p/outer/inner"),
            (state("planning"), Some(index("p/outer")), Slot::CallList, 0),
            "an outer sequence without a state keeps the pipeline's"
        );
        assert_eq!(
            place("p/outer/w"),
            (state("planning"), Some(index("p/outer")), Slot::CallList, 1)
        );
        assert_eq!(
            place("p/outer/inner/w"),
            (
                state("implementing"),
                Some(index("p/outer/inner")),
                Slot::CallList,
                0
            )
        );
        assert_eq!(
            place("p/outer/inner/w/post_comment"),
            (
                state("implementing"),
                Some(index("p/outer/inner/w")),
                Slot::SiteAfter,
                0
            )
        );
        assert_eq!(
            place("p/outer/inner/post_comment"),
            (
                state("planning"),
                Some(index("p/outer/inner")),
                Slot::ActionAfter,
                0
            ),
            "a sequence's own hook keeps the state around its call"
        );
        assert_eq!(
            place("p/w/escalate"),
            (
                state("planning"),
                Some(index("p/w")),
                Slot::SiteOutcome(name("done")),
                0
            )
        );
    }

    #[test]
    fn an_exceeded_chain_tags_its_calls_and_a_held_sequence_resets_the_reach() {
        let actions = json!({
            "w": worker(),
            "r": worker(),
            "inner": { "impl": { "kind": "sequence", "calls": [{ "call": "w" }] } },
        });
        let pipelines = json!({
            "p": {
                "trigger": { "issue": { "type": "Task" } },
                "calls": [
                    { "call": "w", "rounds": [{ "from": "r", "max": 1, "exceeded": [
                        { "call": "r", "after": ["post_comment"] },
                        "inner",
                    ] }] },
                    { "call": "r", "outcome": { "done": [{ "restart": "w" }] } },
                ],
            },
        });
        let ir = ir(actions, pipelines);
        let found = occurrences(&ir);
        let reach = |at_path: &str| {
            let matching: Vec<_> = found.iter().filter(|o| o.path == path(at_path)).collect();
            matching.iter().map(|o| o.reach).collect::<Vec<_>>()
        };
        assert_eq!(reach("p/w"), [Reach::Ordinary]);
        assert!(reach("p/r").contains(&Reach::Ordinary), "the row");
        assert_eq!(reach("p/w/r"), [Reach::Exceeded]);
        assert_eq!(reach("p/w/r/post_comment"), [Reach::Exceeded]);
        assert_eq!(reach("p/w/inner"), [Reach::Exceeded]);
        assert_eq!(
            reach("p/w/inner/w"),
            [Reach::Ordinary],
            "the held sequence's frame"
        );
        assert!(found.iter().all(|o| o.limit == LimitLevel::Outside));
    }

    #[test]
    fn a_limit_chain_tags_its_calls_and_a_called_sequence_s_sites() {
        let actions = json!({
            "w": worker(),
            "inner": { "impl": { "kind": "sequence", "calls": [
                { "call": "w", "after": ["post_comment"] },
            ] } },
        });
        let limited = json!({
            "issue": { "type": "Task" },
            "limit": { "per": "pr", "group": "g", "max": 1, "exceeded": [
                { "call": "escalate", "after": ["post_comment"] },
                "inner",
            ] },
        });
        let pipelines = json!({ "p": { "trigger": limited, "calls": [{ "call": "w" }] } });
        let ir = ir(actions, pipelines);
        let found = occurrences(&ir);
        assert_eq!(at(&found, "p/w").limit, LimitLevel::Outside);
        assert_eq!(at(&found, "p/escalate").limit, LimitLevel::Chain);
        assert_eq!(
            at(&found, "p/escalate/post_comment").limit,
            LimitLevel::Chain
        );
        assert_eq!(at(&found, "p/inner").limit, LimitLevel::Chain);
        assert_eq!(at(&found, "p/inner/w").limit, LimitLevel::Sequence);
        assert_eq!(
            at(&found, "p/inner/w/post_comment").limit,
            LimitLevel::Sequence
        );
        assert!(found.iter().all(|o| o.reach == Reach::Ordinary));
    }

    /// Every slot but a call list and a trigger's limit chain, each with the calls of one call
    /// site, and the order the walk visits them in.
    #[test]
    fn each_chain_of_a_site_and_of_its_action_has_its_slot_index_reach_and_order() {
        let call = |name: &str| json!({ "call": "w", "as": name });
        let mut own = worker();
        own["outcome"] = json!({ "default": [call("own_default")], "done": [call("own_done")] });
        own["on_status"] = json!({
            "cannot_proceed": [call("own_cannot")], "failed": [call("own_failed")],
        });
        own["before"] = json!([call("own_before")]);
        own["after"] = json!([call("own_after"), call("own_after_too")]);
        own["rewind"] = json!([call("own_rewind")]);
        let actions = json!({ "w": worker(), "own": own });
        let pipelines = json!({
            "p": {
                "trigger": { "issue": { "type": "Task" } },
                "calls": [{
                    "call": "own",
                    "outcome": {
                        "default": [
                            { "reset": { "call": "own", "rounds": "own" } },
                            call("site_default"),
                        ],
                        "done": [call("site_done")],
                    },
                    "on_status": {
                        "cannot_proceed": [call("site_cannot")], "failed": [call("site_failed")],
                    },
                    "rounds": [
                        { "from": "own", "max": 1, "exceeded": [
                            { "call": "post_comment", "before": [call("nested")] },
                        ] },
                        { "from": "own", "max": 2, "exceeded": [call("second_exceeded")] },
                    ],
                    "timeouts": [
                        { "after": "1h", "then": [call("first_timeout")] },
                        { "after": "2h", "then": [call("second_timeout")] },
                    ],
                    "before": [call("site_before")],
                    "after": [call("site_after")],
                }],
            },
        });
        let ir = ir(actions, pipelines);
        let found = occurrences(&ir);
        let got: Vec<(String, Slot, usize, Reach)> = found
            .iter()
            .skip(1)
            .map(|o| {
                let holder = &found[o.holder.unwrap()].path;
                assert_eq!(o.path.0[..holder.0.len()], holder.0[..], "{}", o.path);
                let below: Vec<&str> = o.path.0[2..].iter().map(Name::as_str).collect();
                (below.join("/"), o.slot.clone(), o.link, o.reach)
            })
            .collect();
        use Reach::{Exceeded, Ordinary};
        let expected = [
            (
                "site_default",
                Slot::SiteOutcome(name("default")),
                1,
                Ordinary,
            ),
            ("site_done", Slot::SiteOutcome(name("done")), 0, Ordinary),
            (
                "site_failed",
                Slot::SiteStatus(StatusKey::Failed),
                0,
                Ordinary,
            ),
            (
                "site_cannot",
                Slot::SiteStatus(StatusKey::CannotProceed),
                0,
                Ordinary,
            ),
            ("post_comment", Slot::Rounds(0), 0, Exceeded),
            ("post_comment/nested", Slot::SiteBefore, 0, Exceeded),
            ("second_exceeded", Slot::Rounds(1), 0, Exceeded),
            ("first_timeout", Slot::Timeout(0), 0, Ordinary),
            ("second_timeout", Slot::Timeout(1), 0, Ordinary),
            ("site_before", Slot::SiteBefore, 0, Ordinary),
            ("site_after", Slot::SiteAfter, 0, Ordinary),
            (
                "own_default",
                Slot::ActionOutcome(name("default")),
                0,
                Ordinary,
            ),
            ("own_done", Slot::ActionOutcome(name("done")), 0, Ordinary),
            (
                "own_failed",
                Slot::ActionStatus(StatusKey::Failed),
                0,
                Ordinary,
            ),
            (
                "own_cannot",
                Slot::ActionStatus(StatusKey::CannotProceed),
                0,
                Ordinary,
            ),
            ("own_before", Slot::ActionBefore, 0, Ordinary),
            ("own_after", Slot::ActionAfter, 0, Ordinary),
            ("own_after_too", Slot::ActionAfter, 1, Ordinary),
            ("own_rewind", Slot::Rewind, 0, Ordinary),
        ];
        assert_eq!(
            got,
            expected.map(|(at, slot, link, reach)| (at.to_owned(), slot, link, reach))
        );
    }
}
