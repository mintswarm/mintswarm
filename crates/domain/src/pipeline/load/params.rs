//! The `$param.<name>` positions of an action or a pipeline, walked once: listed for phase 3's
//! declaration checks, and replaced by a call site's values when phase 3 substitutes an action.

use std::collections::BTreeMap;

use super::resolve::child_path;
use crate::pipeline::action::{Action, ActionImpl};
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
/// in the holder's own fields), where it stands, and the reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ParamUse {
    /// The holding site's path below the holder; empty in the holder's own fields.
    pub path: CallPath,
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
fn walk_action(action: &mut Action, visit: &mut impl FnMut(&CallPath, Slot<'_>)) {
    let root = CallPath(Vec::new());
    match &mut action.impl_ {
        ActionImpl::Human { who, prompt } => {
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
fn walk_pipeline(pipeline: &mut Pipeline, visit: &mut impl FnMut(&CallPath, Slot<'_>)) {
    let root = CallPath(Vec::new());
    for site in &mut pipeline.calls {
        walk_site(&root, site, visit);
    }
    if let Some(limit) = &mut pipeline.trigger.limit {
        walk_chain(&root, &mut limit.exceeded, visit);
    }
}

fn walk_chain(prefix: &CallPath, chain: &mut Chain, visit: &mut impl FnMut(&CallPath, Slot<'_>)) {
    for link in &mut chain.0 {
        if let ChainEntry::Call(site) = link {
            walk_site(prefix, site, visit);
        }
    }
}

fn walk_site(prefix: &CallPath, site: &mut CallSite, visit: &mut impl FnMut(&CallPath, Slot<'_>)) {
    let path = child_path(prefix, site);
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

/// The `$param.<name>` references of a slot, each with where it stands.
fn slot_refs(path: &CallPath, slot: Slot<'_>, uses: &mut Vec<ParamUse>) {
    let mut add = |position: Position, reference: &ParamRef| {
        uses.push(ParamUse {
            path: path.clone(),
            position,
            reference: reference.clone(),
        });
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

/// Every `$param.<name>` of `action`, in its own fields and its call sites.
pub(super) fn action_refs(action: &Action) -> Vec<ParamUse> {
    let mut uses = Vec::new();
    walk_action(&mut action.clone(), &mut |path, slot| {
        slot_refs(path, slot, &mut uses);
    });
    uses
}

/// Every `$param.<name>` of `pipeline`'s call sites.
pub(super) fn pipeline_refs(pipeline: &Pipeline) -> Vec<ParamUse> {
    let mut uses = Vec::new();
    walk_pipeline(&mut pipeline.clone(), &mut |path, slot| {
        slot_refs(path, slot, &mut uses);
    });
    uses
}

/// `action` with each `$param.<name>` replaced by its value in `values`: a call-site value or
/// `who.action` by the value, a placeholder by literal text, and a `with` binding by the value
/// read as a string binding. Each error is the path below the action of the site that holds
/// it, and what is wrong.
pub(super) fn substitute(
    action: &Action,
    values: &BTreeMap<Name, String>,
) -> Result<Action, Vec<(CallPath, String)>> {
    let mut instance = action.clone();
    let mut errors = Vec::new();
    walk_action(&mut instance, &mut |path, slot| {
        if let Err(message) = substitute_slot(slot, values) {
            errors.push((path.clone(), message));
        }
    });
    if errors.is_empty() {
        Ok(instance)
    } else {
        Err(errors)
    }
}

fn value_of<'v>(
    values: &'v BTreeMap<Name, String>,
    reference: &ParamRef,
) -> Result<&'v str, String> {
    values
        .get(&reference.0)
        .map(String::as_str)
        .ok_or_else(|| format!("`{reference}` is given no value"))
}

fn substitute_slot(slot: Slot<'_>, values: &BTreeMap<Name, String>) -> Result<(), String> {
    match slot {
        Slot::Arg { value, .. } => {
            if let ParamArg::Text(ParamValue::Param(reference)) = value {
                let text = value_of(values, reference)?.to_owned();
                *value = ParamArg::Text(ParamValue::Value(text));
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

/// Replaces each `{$param.<name>}` placeholder of `text` by its value as literal text.
fn substitute_text(text: &mut Interpolated, values: &BTreeMap<Name, String>) -> Result<(), String> {
    let mut segments: Vec<Segment> = Vec::with_capacity(text.0.len());
    for segment in std::mem::take(&mut text.0) {
        let segment = match segment {
            Segment::Placeholder(PlaceholderRef::Param(reference)) => {
                Segment::Text(value_of(values, &reference)?.to_owned())
            }
            other => other,
        };
        match (segments.last_mut(), segment) {
            (Some(Segment::Text(last)), Segment::Text(more)) => last.push_str(&more),
            (_, segment) => segments.push(segment),
        }
    }
    text.0 = segments;
    Ok(())
}
