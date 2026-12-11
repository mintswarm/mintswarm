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
//! - a call phase 3 cut, since its action was already being expanded around it, is checked
//!   against its definition, in its holder's frame, and its own chains and call list are not
//!   walked again;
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

use std::collections::BTreeMap;

use super::driver::{Ir, Namespace};
use super::expand::ExpandedCall;
use super::resolve::{action_chains, child_path};
use super::{EntryCategory, EntryRef, SourceFile};
use crate::pipeline::action::{Action, ActionImpl, InputDecl};
use crate::pipeline::builtins::{self, BuiltinSignature};
use crate::pipeline::call::{CallSite, Chain, ChainEntry};
use crate::pipeline::refs::CallPath;
use crate::pipeline::scalar::Name;

/// Whether an occurrence is reached from a `rounds` entry's `exceeded` chain in its frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Reach {
    /// Not reached from an `exceeded` chain.
    Ordinary,
    /// In an `exceeded` chain, or below one through call-site chains, built-in chain calls and
    /// the own chains of called actions.
    Exceeded,
}

/// Where an occurrence sits relative to a trigger's `limit.exceeded` chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LimitLevel {
    /// Not under a limit chain.
    Outside,
    /// In a limit chain, or below it through call-site chains, built-in chain calls and the own
    /// chains of called actions.
    Chain,
    /// In the call list of a sequence called from a limit chain, or below it, at any depth.
    Sequence,
}

/// The reach and limit level of an occurrence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Tags {
    reach: Reach,
    limit: LimitLevel,
}

impl Tags {
    /// The tags of a row of a pipeline's call list.
    const ROW: Tags = Tags {
        reach: Reach::Ordinary,
        limit: LimitLevel::Outside,
    };

    /// The tags of the calls in a `rounds` entry's `exceeded` chain.
    fn exceeded(self) -> Tags {
        Tags {
            reach: Reach::Exceeded,
            ..self
        }
    }

    /// The tags of the sites of a held sequence's call list.
    fn call_list(self) -> Tags {
        let limit = match self.limit {
            LimitLevel::Outside => LimitLevel::Outside,
            LimitLevel::Chain | LimitLevel::Sequence => LimitLevel::Sequence,
        };
        Tags {
            reach: Reach::Ordinary,
            limit,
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
        for site in &pipeline.calls {
            if let Some(row) = ir.table.rows.get(&child_path(&root, site)) {
                walk.expanded(name, row, frame, Tags::ROW);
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
                ..Tags::ROW
            };
            walk.chain(&place, &limit.exceeded, held, Frame::default(), tags);
        }
    }
    walk.found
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

    /// Visits an expanded call, a row or a held call, in `frame` with `tags`, and everything
    /// below it.
    fn expanded(
        &mut self,
        pipeline: &'a Name,
        call: &'a ExpandedCall,
        frame: Frame<'a>,
        tags: Tags,
    ) {
        let called = match (&call.action, builtins::signature(call.site.call.as_str())) {
            (Some(instance), _) => Called::Instance(instance),
            (None, _) if self.namespace().actions.contains_key(&call.site.call) => {
                Called::Definition(&self.namespace().actions[&call.site.call].value)
            }
            (None, Some(signature)) => Called::Builtin(signature),
            (None, None) => Called::Unknown,
        };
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
        self.site(&place, &call.site, &call.held, frame, tags);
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
        for chain in action_chains(instance) {
            self.chain(&own_place, chain, &call.held, own, tags);
        }
        if let ActionImpl::Sequence { calls } = &instance.impl_ {
            for site in calls {
                let path = child_path(&call.path, site);
                if let Some(row) = self.ir.table.rows.get(&path) {
                    self.expanded(pipeline, row, own, tags.call_list());
                } else if let Some(held) = find(&call.held, &path, site) {
                    self.expanded(pipeline, held, own, tags.call_list());
                }
            }
        }
    }

    /// Visits the chains of `site` at `place`, in `frame`: its `rounds` entries' `exceeded`
    /// chains reached from an `exceeded` chain, the others with `tags`.
    fn site(
        &mut self,
        place: &Place<'_, 'a>,
        site: &'a CallSite,
        held: &'a [ExpandedCall],
        frame: Frame<'a>,
        tags: Tags,
    ) {
        let ordinary = |chain| (chain, tags);
        let chains = site
            .outcome
            .values()
            .chain(site.on_status.values())
            .map(ordinary)
            .chain(
                site.rounds
                    .iter()
                    .map(|rounds| (&rounds.exceeded, tags.exceeded())),
            )
            .chain(site.timeouts.iter().map(|step| &step.then).map(ordinary))
            .chain([&site.before, &site.after].map(ordinary));
        for (chain, tags) in chains {
            self.chain(place, chain, held, frame, tags);
        }
    }

    /// Visits the calls of `chain` at `place`, in `frame` with `tags`: a namespace call as the
    /// held call of `held` with its path and site, a built-in call as it stands.
    fn chain(
        &mut self,
        place: &Place<'_, 'a>,
        chain: &'a Chain,
        held: &'a [ExpandedCall],
        frame: Frame<'a>,
        tags: Tags,
    ) {
        for link in &chain.0 {
            let ChainEntry::Call(site) = link else {
                continue;
            };
            let path = child_path(place.prefix, site);
            if let Some(call) = find(held, &path, site) {
                self.expanded(place.pipeline, call, frame, tags);
                continue;
            }
            let called = match self.namespace().actions.get(&site.call) {
                Some(defined) => Called::Definition(&defined.value),
                None => match builtins::signature(site.call.as_str()) {
                    Some(signature) => Called::Builtin(signature),
                    None => Called::Unknown,
                },
            };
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
            });
            if matches!(called, Called::Builtin(_)) {
                let below = Place {
                    prefix: &path,
                    ..*place
                };
                self.site(&below, site, held, frame, tags);
            }
        }
    }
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
            listing: vec!["pipelines/a.yaml".to_owned()],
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
}
