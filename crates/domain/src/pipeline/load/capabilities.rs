//! Phase 9's capability check: no agent of the namespace declares a capability outside the
//! project's ceiling (`capability_beyond_ceiling`), and the ceiling itself could be read
//! (`bad_ceiling`). A refused ceiling gives that error alone, since nothing can be compared with
//! it.
//!
//! One error is raised per agent, on its entry in the file that defines it. It names every
//! capability beyond the ceiling and every call path that uses the agent:
//!
//! - a call of an action that runs the agent, at its own path;
//! - a call of a built-in with an assessment (`check_verdict`), at its own path, when an action
//!   that runs the agent is reachable from the assessment through the invocation graph, the
//!   assessment itself included. The graph follows nested assessments and `$param.<name>`.
//!
//! An agent that nothing calls is refused too, with no call path.

use std::collections::{BTreeMap, BTreeSet};

use super::driver::{Ir, Namespace};
use super::security::assessment;
use super::{
    ContextCeiling, EntryCategory, EntryRef, LoadContext, LoadError, LoadErrorCode, SourceFile,
};
use super::{termination, walk};
use crate::permissions::Capability;
use crate::pipeline::action::{Action, ActionImpl};
use crate::pipeline::refs::CallPath;
use crate::pipeline::scalar::Name;

/// The calls that use each agent, each the file of its call site and its path, in the walk's
/// order.
type Uses<'a> = BTreeMap<&'a Name, Vec<(SourceFile, CallPath)>>;

/// Phase 9's check that every agent's capabilities are within the context's ceiling.
pub(super) fn within_the_ceiling(ir: &mut Ir, context: &LoadContext) -> Vec<LoadError> {
    let ceiling = match &context.ceiling {
        ContextCeiling::Read(ceiling) => ceiling,
        ContextCeiling::Refused(_) => return context.bad_ceiling().into_iter().collect(),
    };
    let beyond: Vec<(&Name, &SourceFile, Vec<Capability>)> = ir
        .namespace
        .agents
        .iter()
        .map(|(name, agent)| {
            let declared = &agent.value.capabilities;
            let beyond = declared.difference(&ceiling.capabilities).copied();
            (name, &agent.file, beyond.collect())
        })
        .filter(|(_, _, beyond): &(_, _, Vec<Capability>)| !beyond.is_empty())
        .collect();
    if beyond.is_empty() {
        return Vec::new();
    }
    let mut uses = uses(ir);
    beyond
        .into_iter()
        .map(|(name, file, beyond)| {
            error(name, file, &beyond, uses.remove(name).unwrap_or_default())
        })
        .collect()
}

/// The error of the agent `name`, defined in `file`, whose capabilities `beyond` are outside the
/// ceiling and which the calls `uses` use. The message holds every path when there are several,
/// since a reader of the message alone has no other place for them.
fn error(
    name: &Name,
    file: &SourceFile,
    beyond: &[Capability],
    uses: Vec<(SourceFile, CallPath)>,
) -> LoadError {
    let named: Vec<String> = beyond.iter().map(|c| format!("`{c}`")).collect();
    let mut message = format!(
        "the agent declares {}, outside the `capabilities` of the project's ceiling",
        named.join(", ")
    );
    if uses.len() > 1 {
        let paths: Vec<String> = uses.iter().map(|(_, path)| path.to_string()).collect();
        message = format!("{message}, at {}", paths.join(", "));
    }
    let error = LoadError::new(
        LoadErrorCode::CapabilityBeyondCeiling,
        file.clone(),
        message,
    )
    .with_entry(EntryRef::new(EntryCategory::Agent, name.as_str()));
    let mut uses = uses.into_iter();
    match uses.next() {
        Some((_, first)) => error.with_call_path(first).with_related(uses.collect()),
        None => error,
    }
}

/// The calls that use each agent of `ir`.
fn uses(ir: &Ir) -> Uses<'_> {
    let namespace = &ir.namespace;
    let invoked = termination::invoked(namespace);
    let mut uses = Uses::new();
    for o in walk::occurrences(ir) {
        let agents = match (o.called.action(), assessment(o.site)) {
            (Some(action), _) => runs(action).into_iter().collect(),
            (None, Some(assessment)) => reachable(namespace, &invoked, assessment),
            (None, None) => BTreeSet::new(),
        };
        for agent in agents {
            let Some((agent, _)) = namespace.agents.get_key_value(agent) else {
                continue;
            };
            let at = (o.file.clone(), o.path.clone());
            let places = uses.entry(agent).or_default();
            if !places.contains(&at) {
                places.push(at);
            }
        }
    }
    uses
}

/// The agent `action` runs, when it is an agent action.
fn runs(action: &Action) -> Option<&Name> {
    match &action.impl_ {
        ActionImpl::Agent { agent, .. } => Some(agent),
        _ => None,
    }
}

/// The agents run by the action `from` and by every action reachable from it over `invoked`.
fn reachable<'a>(
    namespace: &'a Namespace,
    invoked: &BTreeMap<Name, BTreeSet<Name>>,
    from: &str,
) -> BTreeSet<&'a Name> {
    let mut agents = BTreeSet::new();
    let mut visited = BTreeSet::new();
    let mut pending: Vec<Name> = Name::parse(from).into_iter().collect();
    while let Some(name) = pending.pop() {
        if !visited.insert(name.clone()) {
            continue;
        }
        if let Some(defined) = namespace.actions.get(&name) {
            agents.extend(runs(&defined.value));
        }
        pending.extend(invoked.get(&name).into_iter().flatten().cloned());
    }
    agents
}
