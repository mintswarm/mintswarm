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
//!   that runs the agent is reachable from the assessment, the assessment itself included, over
//!   the actions each action runs ([`runs_of`]). Nested assessments are followed, and one given as
//!   `$param.<name>` with the value each call gives it, so a path whose own calls never run the
//!   agent is not named.
//!
//! An agent that nothing calls is refused too, with no call path.
//!
//! **Limits.** Each of up to 2,000 occurrences may name an assessment that reaches every action,
//! so what an assessment reaches is worked out once, by its name, and each action visited, each
//! edge followed from it and each place kept pays a step from the load's budget. Past the budget
//! the check gives one `expansion_too_large` at the occurrence being followed, in place of its
//! other errors. Places stop being kept once the phase's findings have no room for them.

use std::collections::{BTreeMap, BTreeSet};

use super::driver::{Ir, Namespace};
use super::limits::{Budget, Findings, STEP, Work, path_len};
use super::params;
use super::resolve::visit_sites;
use super::security::assessment;
use super::walk;
use super::{
    ContextCeiling, EntryCategory, EntryRef, LoadContext, LoadError, LoadErrorCode, SourceFile,
};
use crate::permissions::Capability;
use crate::pipeline::action::{Action, ActionImpl};
use crate::pipeline::builtins::{self, ParamType};
use crate::pipeline::call::CallSite;
use crate::pipeline::refs::{CallPath, ParamArg, ParamValue};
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
    let mut budget = std::mem::take(&mut ir.budget);
    let mut cap = std::mem::take(&mut ir.findings);
    let errors = match uses(ir, &mut budget, &mut cap) {
        Ok(mut uses) => beyond
            .into_iter()
            .map(|(name, file, beyond)| {
                error(name, file, &beyond, uses.remove(name).unwrap_or_default())
            })
            .collect(),
        Err(refusal) => refusal.into_iter().collect(),
    };
    ir.budget = budget;
    ir.findings = cap;
    errors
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

/// The calls that use each agent of `ir`, each place paid for from `budget` and kept while `cap`
/// has room; `Err` once the budget refuses, with the refusal the first time it is given.
fn uses<'a>(
    ir: &'a Ir,
    budget: &mut Budget,
    cap: &mut Findings,
) -> Result<Uses<'a>, Option<LoadError>> {
    let namespace = &ir.namespace;
    let graph = runs_of(namespace);
    let mut reached: BTreeMap<&str, BTreeSet<&Name>> = BTreeMap::new();
    let mut uses = Uses::new();
    for o in walk::occurrences(ir) {
        let refusal = |budget: &mut Budget| {
            budget.refusal(Work::CheckingCredentials, o.file, Some(&o.entry), &o.path)
        };
        let agents = match (o.called.action(), assessment(o.site)) {
            (Some(action), _) => runs(action).into_iter().collect(),
            (None, Some(assessment)) => match reached.get(assessment) {
                Some(agents) => agents.clone(),
                None => {
                    let Some(agents) = reachable(namespace, &graph, assessment, budget) else {
                        return Err(refusal(budget));
                    };
                    reached.insert(assessment, agents.clone());
                    agents
                }
            },
            (None, None) => BTreeSet::new(),
        };
        for agent in agents {
            let Some((agent, _)) = namespace.agents.get_key_value(agent) else {
                continue;
            };
            if !budget.spend(STEP) {
                return Err(refusal(budget));
            }
            let at = (o.file.clone(), o.path.clone());
            let places = uses.entry(agent).or_default();
            if !places.contains(&at) && cap.room(at.0.path.len() + path_len(&at.1)) {
                places.push(at);
            }
        }
    }
    Ok(uses)
}

/// The agent `action` runs, when it is an agent action.
fn runs(action: &Action) -> Option<&Name> {
    match &action.impl_ {
        ActionImpl::Agent { agent, .. } => Some(agent),
        _ => None,
    }
}

/// The actions each namespace action runs: those its call sites call, and those its call sites
/// name as a literal for an action-valued parameter of a built-in, given to the built-in itself or
/// to a namespace action whose parameter reaches one, at any depth ([`params::builtin_reach`]).
///
/// A literal is so an edge of the action whose call site gives it, and a `$param.<name>` is no
/// edge: the literal it stands for is one where it is given. One call's values are therefore never
/// taken for another's, and the graph has one node per action however the calls nest.
fn runs_of(namespace: &Namespace) -> BTreeMap<&Name, BTreeSet<Name>> {
    let reach = params::builtin_reach(namespace);
    let run_by_callee = |site: &CallSite, param: &Name| {
        let action_valued = |ty: &ParamType| matches!(ty, ParamType::Action { .. });
        if namespace.actions.contains_key(&site.call) {
            let types = reach.get(&site.call).and_then(|params| params.get(param));
            types.is_some_and(|types| types.iter().any(action_valued))
        } else {
            builtins::signature(site.call.as_str()).is_some_and(|signature| {
                let mut params = signature.params.iter();
                params.any(|sig| sig.name == param.as_str() && action_valued(&sig.ty))
            })
        }
    };
    let mut graph = BTreeMap::new();
    for (name, defined) in &namespace.actions {
        let mut targets = BTreeSet::new();
        let holder = [(name, &defined.value, &defined.file)];
        visit_sites(std::iter::empty(), holder, &mut |_, _, _, site| {
            if namespace.actions.contains_key(&site.call) {
                targets.insert(site.call.clone());
            }
            for (param, value) in &site.params {
                if let ParamArg::Text(ParamValue::Value(text)) = value
                    && run_by_callee(site, param)
                {
                    targets.extend(Name::parse(text));
                }
            }
        });
        graph.insert(name, targets);
    }
    graph
}

/// The agents run by the action `from` and by every action reachable from it over `graph`, each
/// action visited and each edge followed paying a step from `budget`; `None` once it refuses.
fn reachable<'a>(
    namespace: &'a Namespace,
    graph: &BTreeMap<&Name, BTreeSet<Name>>,
    from: &str,
    budget: &mut Budget,
) -> Option<BTreeSet<&'a Name>> {
    let mut agents = BTreeSet::new();
    let mut visited = BTreeSet::new();
    let mut pending: Vec<Name> = Name::parse(from).into_iter().collect();
    while let Some(name) = pending.pop() {
        if !budget.spend(STEP) {
            return None;
        }
        if let Some(defined) = namespace.actions.get(&name) {
            agents.extend(runs(&defined.value));
        }
        for target in graph.get(&name).into_iter().flatten() {
            if !budget.spend(STEP) {
                return None;
            }
            if visited.insert(target.clone()) {
                pending.push(target.clone());
            }
        }
    }
    Some(agents)
}
