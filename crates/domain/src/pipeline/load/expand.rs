//! Phase 3: every call site's load-time values checked against the declarations, sequence
//! nesting refused when it holds a cycle, and each pipeline expanded into the call-path table,
//! one substituted row per call-list site. An integer is admitted only at a built-in's threshold
//! parameter, and a `$setting.<path>` is carried through `$param` into call-site arguments and
//! refused wherever it would reach a text slot.
//!
//! The expansion counts every call it makes, built-ins included, over all pipelines of one load,
//! and stops at the first past [`MAX_CALLS`](super::MAX_CALLS) (`too_many_calls`) or nested more
//! than [`MAX_CALL_DEPTH`](super::MAX_CALL_DEPTH) deep below its pipeline (`nested_too_deep`).
//! Each use of a parameter in an entry's own definition pays a step from the load's budget before
//! it is kept, and each call pays its call site, its action's definition and, per use of a
//! parameter, a step and the value given, before the action is substituted; past the budget the
//! phase gives one `expansion_too_large`. A limit's error replaces the phase's other errors.

use std::collections::BTreeMap;

use serde_json::Value;

use super::driver::{Ir, Namespace, Target};
use super::limits::{Budget, Findings, Refusal, STEP, Tally, Work, refusal_errors, size};
use super::params::{self, ParamUse, Position};
use super::resolve::{Holder, action_chains, child_path, site_chains, site_name, visit_sites};
use super::{EntryCategory, EntryRef, LoadContext, LoadError, LoadErrorCode, SourceFile, graph};
use crate::pipeline::action::{Action, ActionImpl, ParamDecl};
use crate::pipeline::builtins::{self, ParamType};
use crate::pipeline::call::{CallSite, Chain, ChainEntry};
use crate::pipeline::document::Pipeline;
use crate::pipeline::refs::{CallPath, ParamArg, ParamValue};
use crate::pipeline::scalar::Name;

/// The call-path table: each pipeline expanded through its sequences, substituted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CallTable {
    /// One row per call site of a pipeline's or a sequence's call list, by absolute call path.
    pub rows: BTreeMap<CallPath, ExpandedCall>,
    /// The calls of each pipeline's trigger `limit.exceeded` chain, by pipeline.
    pub held: BTreeMap<Name, Vec<ExpandedCall>>,
}

/// A call expanded: where it is written, the call site and the action instance, substituted.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ExpandedCall {
    /// Its absolute call path; a held call's path is its holder's path and its own name, and is
    /// not unique.
    pub path: CallPath,
    /// The file that holds the call site.
    pub file: SourceFile,
    /// The pipeline or action that holds it.
    pub entry: EntryRef,
    /// The call site, substituted.
    pub site: CallSite,
    /// What it calls.
    pub target: Target,
    /// The called action's substituted instance; `None` for a built-in, and for a call cut
    /// because its action's own definition is being read around it, which closes a cycle of
    /// the invocation graph that phase 6 refuses.
    pub action: Option<Action>,
    /// The namespace-action calls of this call's chains and of its action's chains, those in the
    /// chains of a built-in call of these chains included, and, for a held call of a sequence,
    /// the sites of its call list.
    pub held: Vec<ExpandedCall>,
}

/// Phase 3: checks every call site's values, refuses cycles in sequence nesting, and only when
/// both found nothing fills `ir.table`.
pub(super) fn expand(ir: &mut Ir, _: &LoadContext) -> Vec<LoadError> {
    let mut budget = std::mem::take(&mut ir.budget);
    let mut findings = std::mem::take(&mut ir.findings);
    let expanded = expand_within(&ir.namespace, &mut budget, &mut findings);
    ir.budget = budget;
    ir.findings = findings;
    match expanded {
        Ok((table, errors)) => {
            if let Some(table) = table {
                ir.table = table;
            }
            errors
        }
        Err(limit) => refusal_errors(limit),
    }
}

/// Phase 3 within the limits: the table, unless the checks found errors, and every error found;
/// `Err` with the one error of the limit passed.
fn expand_within(
    namespace: &Namespace,
    budget: &mut Budget,
    findings: &mut Findings,
) -> Result<(Option<CallTable>, Vec<LoadError>), Refusal> {
    let mut errors = Vec::new();
    let uses = action_uses(namespace, budget)?;
    refuse_duplicate_sites(namespace, findings, &mut errors);
    check_references(namespace, &uses, budget, findings, &mut errors)?;
    check_values(namespace, &uses, findings, &mut errors);
    refuse_cycles(namespace, findings, &mut errors);
    if !errors.is_empty() {
        return Ok((None, errors));
    }
    let mut expansion = Expansion {
        namespace,
        uses: &uses,
        sizes: BTreeMap::new(),
        rows: BTreeMap::new(),
        errors: Vec::new(),
        tally: Tally::default(),
        budget: std::mem::take(budget),
        limit: None,
    };
    let mut held = BTreeMap::new();
    for (name, defined) in &namespace.pipelines {
        let entry = EntryRef::new(EntryCategory::Pipeline, name.as_str());
        let root = CallPath(vec![name.clone()]);
        let mut stack = Vec::new();
        for site in &defined.value.calls {
            expansion.row(&defined.file, &entry, &root, site, &mut stack);
        }
        if let Some(limit) = &defined.value.trigger.limit {
            let calls = expansion.chain(&defined.file, &entry, &root, &limit.exceeded, &mut stack);
            if !calls.is_empty() {
                held.insert(name.clone(), calls);
            }
        }
    }
    let Expansion {
        rows,
        errors,
        tally,
        budget: spent,
        limit,
        ..
    } = expansion;
    *budget = spent;
    if let Some(error) = tally.into_error().or(limit) {
        return Err(Some(Box::new(error)));
    }
    if budget.is_spent() {
        return Err(None);
    }
    Ok((Some(CallTable { rows, held }), errors))
}

/// The uses of a parameter in each namespace action's own definition, worked out once, each
/// paying a step before it is kept; `Err` with the `expansion_too_large` at the action whose uses
/// end the budget.
fn action_uses<'a>(
    namespace: &'a Namespace,
    budget: &mut Budget,
) -> Result<BTreeMap<&'a Name, Vec<ParamUse>>, Refusal> {
    let mut uses = BTreeMap::new();
    for (name, defined) in &namespace.actions {
        let found = params::action_refs(&defined.value, &mut || budget.spend(STEP));
        if budget.is_spent() {
            let entry = EntryRef::new(EntryCategory::Action, name.as_str());
            let at = CallPath(Vec::new());
            return Err(budget.refused(Work::Expanding, &defined.file, Some(&entry), &at));
        }
        uses.insert(name, found);
    }
    Ok(uses)
}

/// The holders of the namespace, as [`visit_sites`] walks them.
fn holders(
    namespace: &Namespace,
) -> (
    impl Iterator<Item = Holder<'_, Pipeline>>,
    impl Iterator<Item = Holder<'_, Action>>,
) {
    (
        namespace
            .pipelines
            .iter()
            .map(|(name, defined)| (name, &defined.value, &defined.file)),
        namespace
            .actions
            .iter()
            .map(|(name, defined)| (name, &defined.value, &defined.file)),
    )
}

/// Refuses two sites of one call list with the same name, once per name, with the count.
fn refuse_duplicate_sites(
    namespace: &Namespace,
    findings: &mut Findings,
    errors: &mut Vec<LoadError>,
) {
    let pipelines = namespace.pipelines.iter().map(|(name, defined)| {
        let entry = EntryRef::new(EntryCategory::Pipeline, name.as_str());
        (name, entry, &defined.file, &defined.value.calls)
    });
    let actions =
        namespace
            .actions
            .iter()
            .filter_map(|(name, defined)| match &defined.value.impl_ {
                ActionImpl::Sequence { calls } => {
                    let entry = EntryRef::new(EntryCategory::Action, name.as_str());
                    Some((name, entry, &defined.file, calls))
                }
                _ => None,
            });
    for (name, entry, file, calls) in pipelines.chain(actions) {
        let mut by_name: BTreeMap<&Name, usize> = BTreeMap::new();
        for site in calls {
            *by_name.entry(site_name(site)).or_default() += 1;
        }
        for (site, count) in by_name.into_iter().filter(|(_, count)| *count > 1) {
            let path = CallPath(vec![name.clone(), site.clone()]);
            findings.push(
                errors,
                LoadError::new(
                    LoadErrorCode::DuplicateCallPath,
                    file.clone(),
                    format!(
                        "{count} call sites of one call list are named `{site}`; give each its \
                         own `as:`"
                    ),
                )
                .with_entry(entry.clone())
                .with_call_path(path),
            );
        }
    }
}

/// `root` and then `below`.
fn joined(root: &Name, below: &CallPath) -> CallPath {
    let mut path = vec![root.clone()];
    path.extend(below.0.iter().cloned());
    CallPath(path)
}

/// Refuses a `$param.<name>` that its holder does not declare, any `$param` in a pipeline, and a
/// `type: action` parameter's `$param` anywhere but as a built-in call's argument. A pipeline's
/// uses pay a step each, as an action's did ([`action_uses`]).
fn check_references(
    namespace: &Namespace,
    uses: &BTreeMap<&Name, Vec<ParamUse>>,
    budget: &mut Budget,
    findings: &mut Findings,
    errors: &mut Vec<LoadError>,
) -> Result<(), Refusal> {
    for (name, defined) in &namespace.pipelines {
        let entry = EntryRef::new(EntryCategory::Pipeline, name.as_str());
        let found = params::pipeline_refs(&defined.value, &mut || budget.spend(STEP));
        if budget.is_spent() {
            let at = CallPath(Vec::new());
            return Err(budget.refused(Work::Expanding, &defined.file, Some(&entry), &at));
        }
        for found in found {
            findings.push(
                errors,
                LoadError::new(
                    LoadErrorCode::UnknownParam,
                    defined.file.clone(),
                    format!(
                        "a pipeline declares no load-time parameters, so `{}` has no value",
                        found.reference
                    ),
                )
                .with_entry(entry.clone())
                .with_call_path(joined(name, &found.path)),
            );
        }
    }
    for (name, defined) in &namespace.actions {
        let entry = EntryRef::new(EntryCategory::Action, name.as_str());
        for found in uses.get(name).into_iter().flatten() {
            let path = if found.path.0.is_empty() {
                CallPath(Vec::new())
            } else {
                joined(name, &found.path)
            };
            let error = |code, message: String| {
                LoadError::new(code, defined.file.clone(), message)
                    .with_entry(entry.clone())
                    .with_call_path(path.clone())
            };
            match defined.value.params.get(&found.reference.0) {
                None => findings.push(
                    errors,
                    error(
                        LoadErrorCode::UnknownParam,
                        format!("`{name}` declares no parameter `{}`", found.reference.0),
                    ),
                ),
                Some(ParamDecl::Action { .. }) => {
                    // A value for a namespace action's own `type: action` parameter is
                    // check_values' to refuse, whatever the `$param` it names.
                    let allowed_or_checked_there = match &found.position {
                        Position::Arg { call, param } => match namespace.actions.get(call) {
                            None => true,
                            Some(called) => matches!(
                                called.value.params.get(param),
                                Some(ParamDecl::Action { .. })
                            ),
                        },
                        _ => false,
                    };
                    if !allowed_or_checked_there {
                        findings.push(
                            errors,
                            error(
                                LoadErrorCode::ParamForm,
                                format!(
                                    "`{}` is a `type: action` parameter, which stands only as a \
                                     built-in call's argument",
                                    found.reference
                                ),
                            ),
                        );
                    }
                }
                Some(ParamDecl::String {}) => {}
            }
        }
    }
    Ok(())
}

/// The JSON type of a value, as an error names it.
fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "a list",
        Value::Object(_) => "a mapping",
    }
}

/// Whether `call` is a built-in, not shadowed by a namespace action, whose parameter `param` is
/// of type `ty`.
fn builtin_param_of(namespace: &Namespace, call: &Name, param: &Name, ty: ParamType) -> bool {
    !namespace.actions.contains_key(call)
        && builtins::signature(call.as_str()).is_some_and(|signature| {
            signature
                .params
                .iter()
                .any(|sig| sig.name == param.as_str() && sig.ty == ty)
        })
}

/// Whether `call` is a built-in whose parameter `param` is a threshold.
fn builtin_threshold(namespace: &Namespace, call: &Name, param: &Name) -> bool {
    builtin_param_of(namespace, call, param, ParamType::Threshold)
}

/// Whether `call` is a built-in whose parameter `param` is an event list.
fn builtin_events(namespace: &Namespace, call: &Name, param: &Name) -> bool {
    builtin_param_of(namespace, call, param, ParamType::Events)
}

/// Whether `value` is a list of strings, the empty list included.
fn string_list(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().all(Value::is_string))
}

/// Checks every call site's values: each a string, a `$setting.<path>`, a non-negative
/// integer at a built-in's threshold parameter, or a list of strings at a built-in's event list
/// parameter, as `await_event`'s `events`; and for a namespace action every declared
/// parameter given, none undeclared, a `type: action` parameter given a literal name, and no
/// `$setting` given to a parameter that reaches a text slot.
fn check_values(
    namespace: &Namespace,
    uses: &BTreeMap<&Name, Vec<ParamUse>>,
    findings: &mut Findings,
    errors: &mut Vec<LoadError>,
) {
    let text = params::text_params(uses);
    let (pipelines, actions) = holders(namespace);
    visit_sites(pipelines, actions, &mut |file, entry, path, site| {
        let error = |code, message: String| {
            LoadError::new(code, file.clone(), message)
                .with_entry(entry.clone())
                .with_call_path(path.clone())
        };
        let call = &site.call;
        for (param, value) in &site.params {
            if let ParamArg::Other(value) = value
                && !(value.as_u64().is_some() && builtin_threshold(namespace, call, param))
                && !(string_list(value) && builtin_events(namespace, call, param))
            {
                findings.push(
                    errors,
                    error(
                        LoadErrorCode::ParamForm,
                        format!(
                            "the value of `{param}` is {}, but a load-time value is a string, an \
                         integer at a built-in's threshold, or a list of event names at a \
                         built-in's event list",
                            json_type(value)
                        ),
                    ),
                );
            }
        }
        let Some(defined) = namespace.actions.get(call) else {
            return;
        };
        let declared = &defined.value.params;
        for param in declared.keys().filter(|p| !site.params.contains_key(*p)) {
            findings.push(
                errors,
                error(
                    LoadErrorCode::MissingParam,
                    format!(
                        "`{call}` declares the parameter `{param}`, which this call does not give"
                    ),
                ),
            );
        }
        for (param, value) in &site.params {
            match (declared.get(param), value) {
                (None, _) => findings.push(errors, error(
                    LoadErrorCode::UnknownParam,
                    format!("`{call}` declares no parameter `{param}`"),
                )),
                (Some(ParamDecl::Action { .. }), ParamArg::Text(ParamValue::Param(reference))) => {
                    findings.push(errors, error(
                        LoadErrorCode::ParamForm,
                        format!(
                            "`{param}` of `{call}` is a `type: action` parameter, which takes a \
                             literal action name, never `{reference}`"
                        ),
                    ))
                }
                (Some(ParamDecl::Action { .. }), ParamArg::Setting(reference)) => {
                    findings.push(errors, error(
                        LoadErrorCode::ParamForm,
                        format!(
                            "`{param}` of `{call}` is a `type: action` parameter, which takes a \
                             literal action name, never `{reference}`"
                        ),
                    ))
                }
                (Some(ParamDecl::String {}), ParamArg::Setting(reference))
                    if text.get(call).is_some_and(|params| params.contains(param)) =>
                {
                    findings.push(errors, error(
                        LoadErrorCode::ParamForm,
                        format!(
                            "`{param}` of `{call}` reaches a `who`, a placeholder or a `with` \
                             binding, so it takes text, never `{reference}`"
                        ),
                    ))
                }
                _ => {}
            }
        }
    });
}

/// Refuses each cycle of sequence nesting over the whole namespace, once per cycle, naming
/// every call path on it from its first sequence while the phase's findings have room, and how
/// many more there are.
fn refuse_cycles(namespace: &Namespace, findings: &mut Findings, errors: &mut Vec<LoadError>) {
    let calls_of = |name: &Name| match namespace.actions.get(name).map(|d| &d.value.impl_) {
        Some(ActionImpl::Sequence { calls }) => Some(calls),
        _ => None,
    };
    let sequences = namespace
        .actions
        .keys()
        .filter(|name| calls_of(name).is_some())
        .cloned();
    let edges = |name: &Name| {
        calls_of(name)
            .into_iter()
            .flatten()
            .filter(|site| namespace.actions.contains_key(&site.call))
            .map(|site| (site_name(site).clone(), site.call.clone()))
            .collect()
    };
    for cycle in graph::cycles(sequences, edges) {
        if findings.is_full() {
            break;
        }
        let first = &cycle[0].0;
        let mut path = CallPath(vec![first.clone()]);
        let mut related = Vec::new();
        let mut listed = Vec::new();
        let mut more = 0usize;
        for (node, site) in &cycle {
            path.0.push(site.clone());
            if more == 0 {
                let text = path.to_string();
                if findings.room(2 * text.len()) {
                    related.push((namespace.actions[node].file.clone(), path.clone()));
                    listed.push(text);
                    continue;
                }
            }
            more += 1;
        }
        let mut through = listed.join(", ");
        if more > 0 {
            through.push_str(&format!(" and {more} more"));
        }
        findings.push(
            errors,
            LoadError::new(
                LoadErrorCode::SequenceCycle,
                namespace.actions[first].file.clone(),
                format!("the sequence `{first}` calls itself through {through}"),
            )
            .with_entry(EntryRef::new(EntryCategory::Action, first.as_str()))
            .with_call_path(path)
            .with_related(related),
        );
    }
}

/// The expansion of the pipelines: the rows built so far and the substitution errors, the count
/// of calls and the load's budget.
///
/// It recurses through `row`, `held` and `expand_call`, one Rust frame group per level, and
/// `chain` also recurses into itself through the chains of each built-in call in a chain. The
/// stack holds the actions whose own definitions are being read, and a call of an action on it
/// is cut: such a call closes a cycle of the invocation graph, which phase 6 refuses. A call
/// site's chains belong to the definition that holds the site, so they are expanded before the
/// site's action goes on the stack. A held subtree is copied under every row that reaches it, so
/// a shared sequence called from several sites is expanded once per site, and each row then holds
/// everything later phases read about it without a lookup back through other rows. The number of
/// copies grows as the calls one action makes of the next, to the power of the number of actions
/// chained that way, whether those calls are nested or written side by side, so every call is
/// counted first thing in `row`, `held` and the built-in branch of `chain`, before anything is
/// substituted or copied: past [`MAX_CALLS`](super::MAX_CALLS) calls over the load, or a depth of
/// [`MAX_CALL_DEPTH`](super::MAX_CALL_DEPTH) below the pipeline, every later step returns at once.
/// Each call also pays what it copies from the budget before the action is substituted.
struct Expansion<'a> {
    namespace: &'a Namespace,
    uses: &'a BTreeMap<&'a Name, Vec<ParamUse>>,
    /// The size of each action's definition, worked out once.
    sizes: BTreeMap<&'a Name, u64>,
    rows: BTreeMap<CallPath, ExpandedCall>,
    errors: Vec<LoadError>,
    tally: Tally,
    budget: Budget,
    /// The `expansion_too_large` of the call whose payment did not fit.
    limit: Option<LoadError>,
}

impl<'a> Expansion<'a> {
    /// Whether a limit was passed, so nothing more is expanded.
    fn stopped(&self) -> bool {
        self.tally.is_stopped() || self.budget.is_spent()
    }

    /// Counts the call at `path`; `false` once a limit is passed.
    fn enter(&mut self, file: &SourceFile, entry: &EntryRef, path: &CallPath) -> bool {
        !self.budget.is_spent()
            && self
                .tally
                .enter(file, entry, path, path.0.len().saturating_sub(1))
    }

    /// Pays for the call of `site` at `path` before its action is substituted: the size of the
    /// call site, the size of the action's definition, and for each use of a parameter in it a
    /// step and the size of the value given. `false` when the budget is spent.
    fn pay(
        &mut self,
        file: &SourceFile,
        entry: &EntryRef,
        path: &CallPath,
        site: &CallSite,
    ) -> bool {
        let mut units = size(site);
        if let Some((name, defined)) = self.namespace.actions.get_key_value(&site.call) {
            let definition = *self
                .sizes
                .entry(name)
                .or_insert_with(|| size(&defined.value));
            units = units.saturating_add(definition);
            let given: BTreeMap<&Name, u64> = site
                .params
                .iter()
                .map(|(param, value)| (param, size(value)))
                .collect();
            for one in self.uses.get(name).into_iter().flatten() {
                let value = given.get(&one.reference.0).copied().unwrap_or(0);
                units = units.saturating_add(STEP + value);
            }
        }
        if self.budget.spend(units) {
            return true;
        }
        if self.limit.is_none() {
            self.limit = self
                .budget
                .refusal(Work::Expanding, file, Some(entry), path);
        }
        false
    }

    /// What `site` calls, and the called action substituted with the site's values; an error
    /// of the substitution is a `param_form` at its absolute path.
    fn instance(&mut self, site: &CallSite, path: &CallPath) -> (Target, Option<Action>) {
        let Some(defined) = self.namespace.actions.get(&site.call) else {
            return (Target::Builtin, None);
        };
        let target = Target::Defined(defined.file.clone());
        let values: BTreeMap<Name, ParamArg> = site
            .params
            .iter()
            .filter(|(_, value)| {
                matches!(
                    value,
                    ParamArg::Text(ParamValue::Value(_)) | ParamArg::Setting(_)
                )
            })
            .map(|(param, value)| (param.clone(), value.clone()))
            .collect();
        match params::substitute(&defined.value, &values) {
            Ok(action) => (target, Some(action)),
            Err(failures) => {
                for (below, message) in failures {
                    let mut at = path.clone();
                    at.0.extend(below.0.iter().cloned());
                    self.errors.push(
                        LoadError::new(LoadErrorCode::ParamForm, defined.file.clone(), message)
                            .with_entry(EntryRef::new(EntryCategory::Action, site.call.as_str()))
                            .with_call_path(at),
                    );
                }
                (target, None)
            }
        }
    }

    /// The file and entry that define the namespace action `name`.
    fn place(&self, name: &Name) -> (SourceFile, EntryRef) {
        let file = self.namespace.actions[name].file.clone();
        (file, EntryRef::new(EntryCategory::Action, name.as_str()))
    }

    /// Adds the row of the call-list site `site` under `prefix`, and the rows of its sequence's
    /// call list below it; nothing once a limit is passed.
    fn row(
        &mut self,
        file: &SourceFile,
        entry: &EntryRef,
        prefix: &CallPath,
        site: &CallSite,
        stack: &mut Vec<Name>,
    ) {
        let path = child_path(prefix, site);
        if !self.enter(file, entry, &path) {
            return;
        }
        let (target, action, held) = self.expand_call(file, entry, &path, site, stack, true);
        if self.stopped() {
            return;
        }
        self.rows.insert(
            path.clone(),
            ExpandedCall {
                path,
                file: file.clone(),
                entry: entry.clone(),
                site: site.clone(),
                target,
                action,
                held,
            },
        );
    }

    /// The held calls of `chain`: those of its calls whose target is a namespace action, and,
    /// below each built-in call in it, the held calls of that call's own chains.
    fn chain(
        &mut self,
        file: &SourceFile,
        entry: &EntryRef,
        prefix: &CallPath,
        chain: &Chain,
        stack: &mut Vec<Name>,
    ) -> Vec<ExpandedCall> {
        let mut held = Vec::new();
        for link in &chain.0 {
            if self.stopped() {
                break;
            }
            let ChainEntry::Call(site) = link else {
                continue;
            };
            if self.namespace.actions.contains_key(&site.call) {
                held.extend(self.held(file, entry, prefix, site, stack));
            } else {
                let path = child_path(prefix, site);
                if !self.enter(file, entry, &path) {
                    break;
                }
                for below in site_chains(site) {
                    held.extend(self.chain(file, entry, &path, below, stack));
                }
            }
        }
        held
    }

    /// A held call of `site` under `prefix`: cut, with no instance, when its action's own
    /// definition is being read around it (it is on `stack`), which closes a cycle of the
    /// invocation graph that phase 6 refuses; `None` once a limit is passed.
    fn held(
        &mut self,
        file: &SourceFile,
        entry: &EntryRef,
        prefix: &CallPath,
        site: &CallSite,
        stack: &mut Vec<Name>,
    ) -> Option<ExpandedCall> {
        let path = child_path(prefix, site);
        if !self.enter(file, entry, &path) {
            return None;
        }
        let (target, action, held) = if stack.contains(&site.call) {
            let (file, _) = self.place(&site.call);
            (Target::Defined(file), None, Vec::new())
        } else {
            self.expand_call(file, entry, &path, site, stack, false)
        };
        if self.stopped() {
            return None;
        }
        Some(ExpandedCall {
            path,
            file: file.clone(),
            entry: entry.clone(),
            site: site.clone(),
            target,
            action,
            held,
        })
    }

    /// The target and instance of `site` at `path`, and its held calls: those of the site's
    /// chains and of its action's chains, and, when `rows` is false, its sequence's call list.
    /// When `rows` is true, the sequence's call list becomes rows below `path` instead. The call
    /// pays from the budget before its action is substituted.
    ///
    /// The site's chains belong to the definition that holds the site, so they are expanded
    /// before the action goes on `stack`; only its own chains and call list are read with it
    /// there.
    fn expand_call(
        &mut self,
        file: &SourceFile,
        entry: &EntryRef,
        path: &CallPath,
        site: &CallSite,
        stack: &mut Vec<Name>,
        rows: bool,
    ) -> (Target, Option<Action>, Vec<ExpandedCall>) {
        if !self.pay(file, entry, path, site) {
            return (Target::Builtin, None, Vec::new());
        }
        let (target, action) = self.instance(site, path);
        let mut held = Vec::new();
        for chain in site_chains(site) {
            held.extend(self.chain(file, entry, path, chain, stack));
        }
        let Some(instance) = &action else {
            return (target, action, held);
        };
        stack.push(site.call.clone());
        let (own_file, own_entry) = self.place(&site.call);
        for chain in action_chains(instance) {
            held.extend(self.chain(&own_file, &own_entry, path, chain, stack));
        }
        if let ActionImpl::Sequence { calls } = &instance.impl_ {
            for child in calls {
                if self.stopped() {
                    break;
                }
                if rows {
                    self.row(&own_file, &own_entry, path, child, stack);
                } else {
                    held.extend(self.held(&own_file, &own_entry, path, child, stack));
                }
            }
        }
        stack.pop();
        (target, action, held)
    }
}
