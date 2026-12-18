//! Phase 3: every call site's load-time values checked against the declarations, sequence
//! nesting refused when it holds a cycle, and each pipeline expanded into the call-path table,
//! one substituted row per call-list site. An integer is admitted only at a built-in's threshold
//! parameter, and a `$setting.<path>` is carried through `$param` into call-site arguments and
//! refused wherever it would reach a text slot.

use std::collections::BTreeMap;

use serde_json::Value;

use super::driver::{Ir, Namespace, Target};
use super::params::{self, Position};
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
    let namespace = &ir.namespace;
    let mut errors = Vec::new();
    refuse_duplicate_sites(namespace, &mut errors);
    check_references(namespace, &mut errors);
    check_values(namespace, &mut errors);
    refuse_cycles(namespace, &mut errors);
    if !errors.is_empty() {
        return errors;
    }
    let mut expansion = Expansion {
        namespace,
        rows: BTreeMap::new(),
        errors: Vec::new(),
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
    ir.table = CallTable {
        rows: expansion.rows,
        held,
    };
    expansion.errors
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
fn refuse_duplicate_sites(namespace: &Namespace, errors: &mut Vec<LoadError>) {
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
            errors.push(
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
/// `type: action` parameter's `$param` anywhere but as a built-in call's argument.
fn check_references(namespace: &Namespace, errors: &mut Vec<LoadError>) {
    for (name, defined) in &namespace.pipelines {
        let entry = EntryRef::new(EntryCategory::Pipeline, name.as_str());
        for found in params::pipeline_refs(&defined.value) {
            errors.push(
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
        for found in params::action_refs(&defined.value) {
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
                None => errors.push(error(
                    LoadErrorCode::UnknownParam,
                    format!("`{name}` declares no parameter `{}`", found.reference.0),
                )),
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
                        errors.push(error(
                            LoadErrorCode::ParamForm,
                            format!(
                                "`{}` is a `type: action` parameter, which stands only as a \
                                 built-in call's argument",
                                found.reference
                            ),
                        ));
                    }
                }
                Some(ParamDecl::String {}) => {}
            }
        }
    }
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

/// Whether `call` is a built-in whose parameter `param` is a threshold.
fn builtin_threshold(namespace: &Namespace, call: &Name, param: &Name) -> bool {
    !namespace.actions.contains_key(call)
        && builtins::signature(call.as_str()).is_some_and(|signature| {
            signature
                .params
                .iter()
                .any(|sig| sig.name == param.as_str() && sig.ty == ParamType::Threshold)
        })
}

/// Checks every call site's values: each a string, a `$setting.<path>`, or a non-negative
/// integer at a built-in's threshold parameter; and for a namespace action every declared
/// parameter given, none undeclared, a `type: action` parameter given a literal name, and no
/// `$setting` given to a parameter that reaches a text slot.
fn check_values(namespace: &Namespace, errors: &mut Vec<LoadError>) {
    let text = params::text_params(namespace);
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
            {
                errors.push(error(
                    LoadErrorCode::ParamForm,
                    format!(
                        "the value of `{param}` is {}, but a load-time value is a string, or an \
                         integer at a built-in's threshold",
                        json_type(value)
                    ),
                ));
            }
        }
        let Some(defined) = namespace.actions.get(call) else {
            return;
        };
        let declared = &defined.value.params;
        for param in declared.keys().filter(|p| !site.params.contains_key(*p)) {
            errors.push(error(
                LoadErrorCode::MissingParam,
                format!("`{call}` declares the parameter `{param}`, which this call does not give"),
            ));
        }
        for (param, value) in &site.params {
            match (declared.get(param), value) {
                (None, _) => errors.push(error(
                    LoadErrorCode::UnknownParam,
                    format!("`{call}` declares no parameter `{param}`"),
                )),
                (Some(ParamDecl::Action { .. }), ParamArg::Text(ParamValue::Param(reference))) => {
                    errors.push(error(
                        LoadErrorCode::ParamForm,
                        format!(
                            "`{param}` of `{call}` is a `type: action` parameter, which takes a \
                             literal action name, never `{reference}`"
                        ),
                    ))
                }
                (Some(ParamDecl::Action { .. }), ParamArg::Setting(reference)) => {
                    errors.push(error(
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
                    errors.push(error(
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
/// every call path on it from its first sequence.
fn refuse_cycles(namespace: &Namespace, errors: &mut Vec<LoadError>) {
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
        let first = &cycle[0].0;
        let mut path = CallPath(vec![first.clone()]);
        let mut related = Vec::new();
        for (node, site) in &cycle {
            path.0.push(site.clone());
            related.push((namespace.actions[node].file.clone(), path.clone()));
        }
        let listed: Vec<String> = related.iter().map(|(_, path)| path.to_string()).collect();
        errors.push(
            LoadError::new(
                LoadErrorCode::SequenceCycle,
                namespace.actions[first].file.clone(),
                format!(
                    "the sequence `{first}` calls itself through {}",
                    listed.join(", ")
                ),
            )
            .with_entry(EntryRef::new(EntryCategory::Action, first.as_str()))
            .with_call_path(path)
            .with_related(related),
        );
    }
}

/// The expansion of the pipelines: the rows built so far and the substitution errors.
///
/// It recurses through `row`, `held` and `expand_call`, one Rust frame group per level, and
/// `chain` also recurses into itself through the chains of each built-in call in a chain. The
/// stack holds the actions whose own definitions are being read, and a call of an action on it
/// is cut: such a call closes a cycle of the invocation graph, which phase 6 refuses. A call
/// site's chains belong to the definition that holds the site, so they are expanded before the
/// site's action goes on the stack. The depth is therefore bounded by the number of namespace
/// actions times the depth to which a document nests its chains. A held subtree is copied under
/// every row that reaches it, so a shared sequence called from several sites is expanded once
/// per site, and each row then holds everything later phases read about it without a lookup
/// back through other rows. The number of copies grows as the calls one action makes of the
/// next, to the power of the number of actions chained that way, whether those calls are
/// nested or written side by side; no limit is set here.
struct Expansion<'a> {
    namespace: &'a Namespace,
    rows: BTreeMap<CallPath, ExpandedCall>,
    errors: Vec<LoadError>,
}

impl Expansion<'_> {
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
                    at.0.extend(below.0);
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
    /// call list below it.
    fn row(
        &mut self,
        file: &SourceFile,
        entry: &EntryRef,
        prefix: &CallPath,
        site: &CallSite,
        stack: &mut Vec<Name>,
    ) {
        let path = child_path(prefix, site);
        let (target, action, held) = self.expand_call(file, entry, &path, site, stack, true);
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
            let ChainEntry::Call(site) = link else {
                continue;
            };
            if self.namespace.actions.contains_key(&site.call) {
                held.push(self.held(file, entry, prefix, site, stack));
            } else {
                let path = child_path(prefix, site);
                for below in site_chains(site) {
                    held.extend(self.chain(file, entry, &path, below, stack));
                }
            }
        }
        held
    }

    /// A held call of `site` under `prefix`: cut, with no instance, when its action's own
    /// definition is being read around it (it is on `stack`), which closes a cycle of the
    /// invocation graph that phase 6 refuses.
    fn held(
        &mut self,
        file: &SourceFile,
        entry: &EntryRef,
        prefix: &CallPath,
        site: &CallSite,
        stack: &mut Vec<Name>,
    ) -> ExpandedCall {
        let path = child_path(prefix, site);
        let (target, action, held) = if stack.contains(&site.call) {
            let (file, _) = self.place(&site.call);
            (Target::Defined(file), None, Vec::new())
        } else {
            self.expand_call(file, entry, &path, site, stack, false)
        };
        ExpandedCall {
            path,
            file: file.clone(),
            entry: entry.clone(),
            site: site.clone(),
            target,
            action,
            held,
        }
    }

    /// The target and instance of `site` at `path`, and its held calls: those of the site's
    /// chains and of its action's chains, and, when `rows` is false, its sequence's call list.
    /// When `rows` is true, the sequence's call list becomes rows below `path` instead.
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
                if rows {
                    self.row(&own_file, &own_entry, path, child, stack);
                } else {
                    held.push(self.held(&own_file, &own_entry, path, child, stack));
                }
            }
        }
        stack.pop();
        (target, action, held)
    }
}
