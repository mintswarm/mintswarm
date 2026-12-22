//! The `$param.<name>` positions of an action or a pipeline, walked once: listed for phase 3's
//! declaration checks, and replaced by a call site's values when phase 3 substitutes an action.
//! A `$setting.<path>` value is carried on only into call-site arguments; [`text_params`] gives
//! the parameters through which one would reach a text slot instead, and [`builtin_reach`] the
//! built-in parameter types each parameter reaches.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use super::driver::Namespace;
use super::resolve::child_path;
use crate::pipeline::action::{Action, ActionImpl};
use crate::pipeline::builtins::{self, ParamType};
use crate::pipeline::call::{CallSite, Chain, ChainEntry};
use crate::pipeline::document::Pipeline;
use crate::pipeline::interpolation::{Interpolated, PlaceholderRef, Segment};
use crate::pipeline::refs::{CallPath, InputBinding, ParamArg, ParamRef, ParamValue};
use crate::pipeline::scalar::Name;

/// Where a `$param.<name>` stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Position {
    /// A call site's `params` value: the site's call, and the parameter it gives.
    Arg {
        /// The action the site calls.
        call: Name,
        /// The parameter the value is given for.
        param: Name,
    },
    /// An input binding under `with`.
    Binding,
    /// A placeholder, in a human `prompt` or a `{ template }` binding.
    Placeholder,
    /// A human action's `who.action`.
    Who,
}

/// One `$param.<name>`: the call path of the site that holds it, relative to its holder (empty
/// in the holder's own fields), where it stands, and the reference. The uses of one site share
/// its path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ParamUse {
    /// The holding site's path below the holder; empty in the holder's own fields.
    pub path: Rc<CallPath>,
    /// Where it stands.
    pub position: Position,
    /// The reference.
    pub reference: ParamRef,
}

/// A position that may hold a `$param.<name>`.
enum Slot<'s> {
    /// A call site's `params` value.
    Arg {
        call: &'s Name,
        param: &'s Name,
        value: &'s mut ParamArg,
    },
    /// An input binding under `with`.
    Binding(&'s mut InputBinding),
    /// A human action's `prompt`.
    Prompt(&'s mut Interpolated),
    /// A human action's `who.action`.
    Who(&'s mut ParamValue),
}

/// Calls `visit` with every slot of `action`: its human `who` and `prompt`, and every call site
/// of its call list and its chains, each with its path below the action.
fn walk_action(action: &mut Action, visit: &mut impl FnMut(&Rc<CallPath>, Slot<'_>)) {
    let root = Rc::new(CallPath(Vec::new()));
    match &mut action.impl_ {
        ActionImpl::Human { who, prompt, .. } => {
            visit(&root, Slot::Who(&mut who.action));
            visit(&root, Slot::Prompt(prompt));
        }
        ActionImpl::Sequence { calls } => {
            for site in calls {
                walk_site(&root, site, visit);
            }
        }
        ActionImpl::Agent { .. } | ActionImpl::Command { .. } => {}
    }
    let chains = action
        .outcome
        .values_mut()
        .chain(action.on_status.values_mut())
        .chain([&mut action.before, &mut action.after, &mut action.rewind]);
    for chain in chains {
        walk_chain(&root, chain, visit);
    }
}

/// Calls `visit` with every slot of `pipeline`'s call sites, in its call list and in its
/// trigger's `limit.exceeded` chain.
fn walk_pipeline(pipeline: &mut Pipeline, visit: &mut impl FnMut(&Rc<CallPath>, Slot<'_>)) {
    let root = Rc::new(CallPath(Vec::new()));
    for site in &mut pipeline.calls {
        walk_site(&root, site, visit);
    }
    if let Some(limit) = &mut pipeline.trigger.limit {
        walk_chain(&root, &mut limit.exceeded, visit);
    }
}

fn walk_chain(
    prefix: &CallPath,
    chain: &mut Chain,
    visit: &mut impl FnMut(&Rc<CallPath>, Slot<'_>),
) {
    for link in &mut chain.0 {
        if let ChainEntry::Call(site) = link {
            walk_site(prefix, site, visit);
        }
    }
}

fn walk_site(
    prefix: &CallPath,
    site: &mut CallSite,
    visit: &mut impl FnMut(&Rc<CallPath>, Slot<'_>),
) {
    let path = Rc::new(child_path(prefix, site));
    let call = &site.call;
    for (param, value) in &mut site.params {
        visit(&path, Slot::Arg { call, param, value });
    }
    for binding in site.with.values_mut() {
        visit(&path, Slot::Binding(binding));
    }
    let chains = site
        .outcome
        .values_mut()
        .chain(site.on_status.values_mut())
        .chain(site.rounds.iter_mut().map(|rounds| &mut rounds.exceeded))
        .chain(site.timeouts.iter_mut().map(|step| &mut step.then))
        .chain([&mut site.before, &mut site.after]);
    for chain in chains {
        walk_chain(&path, chain, visit);
    }
}

/// The `$param.<name>` references of a slot, each with where it stands, each kept only when
/// `pay` accepts it.
fn slot_refs(
    path: &Rc<CallPath>,
    slot: Slot<'_>,
    uses: &mut Vec<ParamUse>,
    pay: &mut impl FnMut() -> bool,
) {
    let mut add = |position: Position, reference: &ParamRef| {
        if pay() {
            uses.push(ParamUse {
                path: Rc::clone(path),
                position,
                reference: reference.clone(),
            });
        }
    };
    match slot {
        Slot::Arg {
            call,
            param,
            value: ParamArg::Text(ParamValue::Param(reference)),
        } => add(
            Position::Arg {
                call: call.clone(),
                param: param.clone(),
            },
            reference,
        ),
        Slot::Binding(InputBinding::Param(reference)) => add(Position::Binding, reference),
        Slot::Binding(InputBinding::Template(text)) | Slot::Prompt(text) => {
            for segment in &text.0 {
                if let Segment::Placeholder(PlaceholderRef::Param(reference)) = segment {
                    add(Position::Placeholder, reference);
                }
            }
        }
        Slot::Who(ParamValue::Param(reference)) => add(Position::Who, reference),
        Slot::Arg { .. } | Slot::Binding(_) | Slot::Who(_) => {}
    }
}

/// Every `$param.<name>` of `action`, in its own fields and its call sites, each kept only when
/// `pay` accepts it.
pub(super) fn action_refs(action: &Action, pay: &mut impl FnMut() -> bool) -> Vec<ParamUse> {
    let mut uses = Vec::new();
    walk_action(&mut action.clone(), &mut |path, slot| {
        slot_refs(path, slot, &mut uses, pay);
    });
    uses
}

/// Every `$param.<name>` of `pipeline`'s call sites, each kept only when `pay` accepts it.
pub(super) fn pipeline_refs(pipeline: &Pipeline, pay: &mut impl FnMut() -> bool) -> Vec<ParamUse> {
    let mut uses = Vec::new();
    walk_pipeline(&mut pipeline.clone(), &mut |path, slot| {
        slot_refs(path, slot, &mut uses, pay);
    });
    uses
}

/// The parameters of each namespace action through which a value reaches a text slot: a `who`,
/// a placeholder or a `with` binding, where it stands directly or where it is given to a
/// namespace action's parameter that reaches one, followed to a fixed point, over the `uses` of
/// each action ([`action_refs`]).
pub(super) fn text_params(uses: &BTreeMap<&Name, Vec<ParamUse>>) -> BTreeMap<Name, BTreeSet<Name>> {
    let mut found: BTreeMap<Name, BTreeSet<Name>> = BTreeMap::new();
    loop {
        let mut added = false;
        for (name, refs) in uses {
            for one in refs {
                let reaches = match &one.position {
                    Position::Who | Position::Placeholder | Position::Binding => true,
                    Position::Arg { call, param } => {
                        found.get(call).is_some_and(|params| params.contains(param))
                    }
                };
                if reaches {
                    added |= found
                        .entry((*name).clone())
                        .or_default()
                        .insert(one.reference.0.clone());
                }
            }
        }
        if !added {
            return found;
        }
    }
}

/// The built-in parameter types each namespace action parameter reaches: where it is given as a
/// built-in call's argument, or to a namespace action's parameter that reaches one, followed to a
/// fixed point. A `$setting` given at a call that phase 3 cut is checked against these types.
pub(super) fn builtin_reach(
    namespace: &Namespace,
) -> BTreeMap<Name, BTreeMap<Name, Vec<ParamType>>> {
    let uses: BTreeMap<&Name, Vec<ParamUse>> = namespace
        .actions
        .iter()
        .map(|(name, defined)| (name, action_refs(&defined.value, &mut || true)))
        .collect();
    let mut found: BTreeMap<Name, BTreeMap<Name, Vec<ParamType>>> = BTreeMap::new();
    loop {
        let mut added = false;
        for (name, refs) in &uses {
            for one in refs {
                let Position::Arg { call, param } = &one.position else {
                    continue;
                };
                let reached: Vec<ParamType> = if namespace.actions.contains_key(call) {
                    found
                        .get(call)
                        .and_then(|params| params.get(param))
                        .cloned()
                        .unwrap_or_default()
                } else {
                    builtins::signature(call.as_str())
                        .and_then(|signature| {
                            signature
                                .params
                                .iter()
                                .find(|sig| sig.name == param.as_str())
                        })
                        .map(|sig| vec![sig.ty])
                        .unwrap_or_default()
                };
                let types = found
                    .entry((*name).clone())
                    .or_default()
                    .entry(one.reference.0.clone())
                    .or_default();
                for ty in reached {
                    if !types.contains(&ty) {
                        types.push(ty);
                        added = true;
                    }
                }
            }
        }
        if !added {
            return found;
        }
    }
}

/// `action` with each `$param.<name>` replaced by its value in `values`: a call-site value by
/// the value as given, `$setting.<path>` included, `who.action` by the value, a placeholder by
/// literal text, and a `with` binding by the value read as a string binding. A `$setting` given
/// for a `$param` in `who`, a placeholder or a binding is an error. Each error is the path below
/// the action of the site that holds it, shared by the errors of one site, and what is wrong.
pub(super) fn substitute(
    action: &Action,
    values: &BTreeMap<Name, ParamArg>,
) -> Result<Action, Vec<(Rc<CallPath>, String)>> {
    let mut instance = action.clone();
    let mut errors = Vec::new();
    walk_action(&mut instance, &mut |path, slot| {
        if let Err(message) = substitute_slot(slot, values) {
            errors.push((Rc::clone(path), message));
        }
    });
    if errors.is_empty() {
        Ok(instance)
    } else {
        Err(errors)
    }
}

/// The value given for `reference`, as a call-site argument takes it.
fn arg_of<'v>(
    values: &'v BTreeMap<Name, ParamArg>,
    reference: &ParamRef,
) -> Result<&'v ParamArg, String> {
    values
        .get(&reference.0)
        .ok_or_else(|| format!("`{reference}` is given no value"))
}

/// The text given for `reference`, as a text slot takes it; a `$setting` is refused.
fn value_of<'v>(
    values: &'v BTreeMap<Name, ParamArg>,
    reference: &ParamRef,
) -> Result<&'v str, String> {
    match arg_of(values, reference)? {
        ParamArg::Text(ParamValue::Value(text)) => Ok(text),
        ParamArg::Setting(setting) => Err(format!(
            "`{reference}` is given `{setting}`, which only a built-in's mode or threshold \
             argument takes, never a text position"
        )),
        other => Err(format!(
            "`{reference}` is given {}, which is no text",
            serde_json::to_string(other).unwrap_or_default()
        )),
    }
}

fn substitute_slot(slot: Slot<'_>, values: &BTreeMap<Name, ParamArg>) -> Result<(), String> {
    match slot {
        Slot::Arg { value, .. } => {
            if let ParamArg::Text(ParamValue::Param(reference)) = value {
                *value = arg_of(values, reference)?.clone();
            }
        }
        Slot::Who(value) => {
            if let ParamValue::Param(reference) = value {
                *value = ParamValue::Value(value_of(values, reference)?.to_owned());
            }
        }
        Slot::Binding(binding) => match binding {
            InputBinding::Param(reference) => {
                let reference = reference.clone();
                let text = value_of(values, &reference)?;
                *binding = InputBinding::parse(text).map_err(|error| {
                    format!("the value given for `{reference}` is no input binding: {error}")
                })?;
            }
            InputBinding::Template(text) => substitute_text(text, values)?,
            InputBinding::Artefact(_) | InputBinding::Input(_) | InputBinding::Provider(_) => {}
        },
        Slot::Prompt(text) => substitute_text(text, values)?,
    }
    Ok(())
}

/// Replaces each `{$param.<name>}` placeholder of `text` by its value as literal text, an empty
/// one by nothing, so the segments are those [`Interpolated::parse`] reads from the result.
fn substitute_text(
    text: &mut Interpolated,
    values: &BTreeMap<Name, ParamArg>,
) -> Result<(), String> {
    let mut segments: Vec<Segment> = Vec::with_capacity(text.0.len());
    for segment in std::mem::take(&mut text.0) {
        let segment = match segment {
            Segment::Placeholder(PlaceholderRef::Param(reference)) => {
                Segment::Text(value_of(values, &reference)?.to_owned())
            }
            other => other,
        };
        if matches!(&segment, Segment::Text(text) if text.is_empty()) {
            continue;
        }
        match (segments.last_mut(), segment) {
            (Some(Segment::Text(last)), Segment::Text(more)) => last.push_str(&more),
            (_, segment) => segments.push(segment),
        }
    }
    text.0 = segments;
    Ok(())
}
