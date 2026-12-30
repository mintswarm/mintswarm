//! Phase 4: the type check. Every call occurrence of the call-path table is checked against the
//! namespace, the built-in signatures and providers, and the context's tracker action names, and
//! every declared kind name is resolved.
//!
//! Once per definition, every kind an action's inputs, outputs and `type: action` parameters
//! declare must resolve, so must every custom kind's `builtin` frontmatter, and a human action
//! that no occurrence calls must have a literal `who` among the context's names. Per occurrence:
//! each `with` binding against the called action's inputs, its source typed by its reference,
//! its frame or its provider; each required input left unbound; a sequence instance's outputs'
//! `from`; a built-in's load-time parameters, a mode or threshold argument as a literal of its
//! type or a `$setting.<path>` the context's settings hold with a value of its type, and no
//! `$setting` at any other built-in parameter; `check_verdict`'s flat `with` against its
//! assessment's inputs; each `type: action` value's outputs; each outcome key against the called
//! action's known outcomes; and a human action's substituted `who`. A built-in's event list, as
//! `await_event`'s `events`, is a non-empty list of catalogue events, each given once, which
//! narrows the call's known outcomes to the events it names: a missing or empty list is
//! `no_events`, an unknown name `unknown_event`, a repeat `duplicate_event`, an outcome key it
//! does not name `unnamed_event`, and a single `timeout:` on its site `timeout_form`. A call phase 3 cut is checked
//! against its definition, its `$param` `who` taken from the cut site's own values. Each call of a
//! built-in that takes a mode or a threshold is kept in `ir.verdicts`, both resolved, and each
//! value a cut call gives, literal or `$setting`, is checked against the built-in parameter types
//! its parameter reaches, directly or by forwarding.
//!
//! A `{ provided: origin_run }` read in a pipeline with no opening run, one triggered by a `pr`
//! trigger holding a lifecycle or check event or by a `comment` trigger on a PR, is
//! `no_opening_run`, and its ref is not checked against candidate origins.
//!
//! The outcome-field, evidence and `approves` rules run once per definition too ([`outcomes`]).
//!
//! Findings fold into errors: a `kind_mismatch` on its code, called action, input and declared
//! kinds, naming each call path with the kind bound there; any other finding on its code, called
//! action, input or output and offending value, naming each call path. The error sits at the first
//! call path, and `related` lists the others, so an override that breaks every call site of a pack
//! action is one error that lists them all.
//!
//! Each occurrence, built-ins included, pays from the load's budget before anything is kept for
//! it: a step, the size of its call site, and the size of each namespace definition it reads, the
//! called action's and that of any action a parameter names, each worked out once. Each cross-run
//! ref pays a step per candidate origin before the candidates are copied. Past the budget the
//! phase gives one `expansion_too_large` at the occurrence. Findings are kept while the phase's
//! text has room.

use std::collections::{BTreeMap, BTreeSet};

use super::driver::{Ir, Namespace};
use super::kinds::{KindResolver, Source, Wanted, data_only, sources_text};
use super::limits::{Budget, Findings, STEP, Work, size};
use super::origins::Origins;
use super::outcomes;
use super::params;
use super::resolve::{site_chains, site_name};
use super::settings::{self, Argument, Problem, VerdictCall};
use super::walk::{self, Called, Occurrence};
use super::{EntryCategory, EntryRef, LoadContext, LoadError, LoadErrorCode, SourceFile};
use crate::pipeline::action::{Action, ActionImpl, InputDecl, Kinds, ParamDecl};
use crate::pipeline::agent::FrontmatterDecl;
use crate::pipeline::builtins::{
    self, BuiltinSignature, InputSig, Inputs, ParamSig, ParamType, ProviderKind,
};
use crate::pipeline::call::{CallSite, ChainEntry};
use crate::pipeline::events::{EVENT_NAMES, Event};
use crate::pipeline::refs::{
    CallPath, CrossRunRef, InputBinding, ParamArg, ParamValue, SettingRef,
};
use crate::pipeline::scalar::Name;
use crate::pipeline::trigger::{CommentSubject, PrEventClass, TriggerOn};

/// Phase 4: returns every error the type check finds, folded.
pub(super) fn typecheck(ir: &mut Ir, context: &LoadContext) -> Vec<LoadError> {
    let budget = std::mem::take(&mut ir.budget);
    let cap = std::mem::take(&mut ir.findings);
    let (findings, verdicts, mut budget, cap, limit) = {
        let ir = &*ir;
        let found = walk::occurrences(ir);
        let mut checker = Checker {
            ir,
            namespace: &ir.namespace,
            kinds: KindResolver::new(&ir.namespace),
            origins: Origins::new(ir, &found),
            context,
            findings: Vec::new(),
            verdicts: Vec::new(),
            reach: params::builtin_reach(&ir.namespace),
            budget,
            cap,
            sizes: BTreeMap::new(),
            limit: None,
        };
        checker.definitions(&found);
        for occurrence in &found {
            if !checker.pay(occurrence) {
                break;
            }
            checker.occurrence(occurrence);
            if checker.budget.is_spent() {
                break;
            }
        }
        (
            checker.findings,
            checker.verdicts,
            checker.budget,
            checker.cap,
            checker.limit,
        )
    };
    let spent = budget.is_spent();
    ir.budget = std::mem::take(&mut budget);
    if spent {
        ir.findings = cap;
        return limit.into_iter().collect();
    }
    ir.verdicts = verdicts;
    let mut errors = fold(findings);
    let mut cap = cap;
    errors.extend(outcomes::check(
        ir,
        &KindResolver::new(&ir.namespace),
        &mut cap,
    ));
    ir.findings = cap;
    errors
}

/// One finding: its code, the key it folds on, where it is, and what is wrong.
#[derive(Debug, Clone)]
pub(super) struct Finding {
    pub(super) code: LoadErrorCode,
    pub(super) key: Vec<String>,
    pub(super) file: SourceFile,
    pub(super) entry: EntryRef,
    pub(super) path: CallPath,
    /// What is wrong, without the call paths.
    pub(super) message: String,
    /// For a `kind_mismatch`, the kind bound at `path`.
    pub(super) bound: Option<String>,
}

/// The findings folded into errors, in the order their first finding was found.
pub(super) fn fold(findings: Vec<Finding>) -> Vec<LoadError> {
    let mut order: Vec<(LoadErrorCode, Vec<String>)> = Vec::new();
    let mut groups: BTreeMap<(&'static str, Vec<String>), Vec<Finding>> = BTreeMap::new();
    for finding in findings {
        let group = (finding.code.as_str(), finding.key.clone());
        let places = groups.entry(group).or_default();
        if places.is_empty() {
            order.push((finding.code, finding.key.clone()));
        }
        let repeated = places.iter().any(|seen| {
            seen.file == finding.file && seen.path == finding.path && seen.bound == finding.bound
        });
        if !repeated {
            places.push(finding);
        }
    }
    order
        .into_iter()
        .map(|(code, key)| {
            let places = &groups[&(code.as_str(), key)];
            let first = &places[0];
            let message = match code {
                LoadErrorCode::KindMismatch => {
                    let bound: Vec<String> = places
                        .iter()
                        .map(|place| {
                            format!(
                                "{} gives `{}`",
                                place.path,
                                place.bound.as_deref().unwrap_or("")
                            )
                        })
                        .collect();
                    format!("{}, but {}", first.message, bound.join(", "))
                }
                _ if places.len() > 1 => {
                    let paths: Vec<String> = places.iter().map(|p| p.path.to_string()).collect();
                    format!("{}, at {}", first.message, paths.join(", "))
                }
                _ => first.message.clone(),
            };
            LoadError::new(code, first.file.clone(), message)
                .with_entry(first.entry.clone())
                .with_call_path(first.path.clone())
                .with_related(
                    places[1..]
                        .iter()
                        .map(|place| (place.file.clone(), place.path.clone()))
                        .collect(),
                )
        })
        .collect()
}

/// The inputs a call binds: a namespace action's declarations or a built-in's signature.
#[derive(Debug, Clone, Copy)]
enum InputsOf<'a> {
    Namespace(&'a BTreeMap<Name, InputDecl>),
    Builtin(&'static [InputSig]),
}

impl<'a> InputsOf<'a> {
    /// What the input `name` accepts, `None` when there is no such input.
    fn wanted(&self, name: &str) -> Option<Wanted<'a>> {
        match self {
            InputsOf::Namespace(inputs) => inputs
                .iter()
                .find(|(input, _)| input.as_str() == name)
                .map(|(_, decl)| Wanted::Declared(&decl.kind)),
            InputsOf::Builtin(inputs) => inputs
                .iter()
                .find(|input| input.name == name)
                .map(|input| Wanted::Types(input.types)),
        }
    }

    /// The names of the inputs a call must bind.
    fn required(&self) -> Vec<String> {
        match self {
            InputsOf::Namespace(inputs) => inputs
                .iter()
                .filter(|(_, decl)| !decl.optional)
                .map(|(name, _)| name.to_string())
                .collect(),
            InputsOf::Builtin(inputs) => inputs
                .iter()
                .filter(|input| !input.optional)
                .map(|input| input.name.to_owned())
                .collect(),
        }
    }
}

/// The kind names `kinds` lists.
fn kind_names(kinds: &Kinds) -> Vec<&Name> {
    match kinds {
        Kinds::One(name) => vec![name],
        Kinds::Any(names) => names.iter().collect(),
    }
}

/// The outcomes in the `exit` entries of `site`'s chains, and of the chains of the calls in them,
/// stopping at a nested sequence's own call list.
fn exits(site: &CallSite, found: &mut BTreeSet<String>) {
    for chain in site_chains(site) {
        for entry in &chain.0 {
            match entry {
                ChainEntry::Exit(outcome) => {
                    found.insert(outcome.as_str().to_owned());
                }
                ChainEntry::Call(nested) => exits(nested, found),
                _ => {}
            }
        }
    }
}

/// The outcomes `action` can return and a call site may route: a sequence's `exit`s and `done`;
/// any other action's declared outcomes, its own outcome-map keys and a command's exit-code
/// outcomes, or only `done` when it has none.
pub(super) fn known_outcomes(action: &Action) -> BTreeSet<String> {
    let mut known = BTreeSet::new();
    if let ActionImpl::Sequence { calls } = &action.impl_ {
        for site in calls {
            exits(site, &mut known);
        }
        known.insert("done".to_owned());
        return known;
    }
    known.extend(action.outcomes.iter().map(|o| o.as_str().to_owned()));
    known.extend(
        action
            .outcome
            .keys()
            .filter(|key| key.as_str() != "default")
            .map(ToString::to_string),
    );
    if let ActionImpl::Command { exit_codes, .. } = &action.impl_ {
        known.extend(exit_codes.0.values().map(|o| o.as_str().to_owned()));
    }
    if known.is_empty() {
        known.insert("done".to_owned());
    }
    known
}

/// The literal text of a call site's value for `param`, when it gives one.
fn literal<'a>(site: &'a CallSite, param: &str) -> Option<&'a str> {
    site.params
        .iter()
        .find(|(name, _)| name.as_str() == param)
        .and_then(|(_, value)| match value {
            ParamArg::Text(ParamValue::Value(text)) => Some(text.as_str()),
            _ => None,
        })
}

/// The checker: what it reads, and the findings so far.
struct Checker<'a> {
    ir: &'a Ir,
    namespace: &'a Namespace,
    kinds: KindResolver,
    origins: Origins,
    context: &'a LoadContext,
    findings: Vec<Finding>,
    verdicts: Vec<VerdictCall>,
    /// The built-in parameter types each namespace action parameter reaches.
    reach: BTreeMap<Name, BTreeMap<Name, Vec<ParamType>>>,
    /// What the load has spent.
    budget: Budget,
    /// The text of the findings kept.
    cap: Findings,
    /// The size of each namespace definition read, worked out once.
    sizes: BTreeMap<Name, u64>,
    /// The `expansion_too_large` of the occurrence whose payment did not fit.
    limit: Option<LoadError>,
}

impl Checker<'_> {
    /// The size of the namespace action `name`'s definition, worked out once; 0 for any other
    /// name.
    fn definition_size(&mut self, name: &Name) -> u64 {
        if let Some(size) = self.sizes.get(name) {
            return *size;
        }
        let Some(defined) = self.namespace.actions.get(name) else {
            return 0;
        };
        let units = size(&defined.value);
        self.sizes.insert(name.clone(), units);
        units
    }

    /// Pays `units` for the occurrence `o`; `false`, with the refusal recorded, when they do not
    /// fit.
    fn spend(&mut self, o: &Occurrence<'_>, units: u64) -> bool {
        if self.budget.spend(units) {
            return true;
        }
        if self.limit.is_none() {
            self.limit = self
                .budget
                .refusal(Work::CheckingTypes, o.file, Some(&o.entry), &o.path);
        }
        false
    }

    /// Pays for the occurrence `o` before anything is kept for it: a step, the size of its call
    /// site, and the size of the definition of the action it calls and of each action a literal
    /// parameter value names.
    fn pay(&mut self, o: &Occurrence<'_>) -> bool {
        let mut units = STEP.saturating_add(size(o.site));
        units = units.saturating_add(self.definition_size(&o.site.call));
        for value in o.site.params.values() {
            if let ParamArg::Text(ParamValue::Value(text)) = value
                && let Ok(named) = Name::parse(text)
            {
                units = units.saturating_add(self.definition_size(&named));
            }
        }
        self.spend(o, units)
    }

    /// Whether the findings have room for one more of `message` at `path`.
    fn room(&mut self, message: &str, path: &CallPath) -> bool {
        let path: usize = path.0.iter().map(|name| name.as_str().len() + 1).sum();
        self.cap.room(message.len() + path)
    }

    /// Adds a finding of the occurrence `o`.
    fn at(
        &mut self,
        o: &Occurrence<'_>,
        code: LoadErrorCode,
        key: &[&str],
        message: String,
        bound: Option<String>,
    ) {
        if !self.room(&message, &o.path) {
            return;
        }
        self.findings.push(Finding {
            code,
            key: key.iter().map(|part| (*part).to_owned()).collect(),
            file: o.file.clone(),
            entry: o.entry.clone(),
            path: o.path.clone(),
            message,
            bound,
        });
    }

    /// Adds a finding of a definition, with no call path.
    fn of_definition(
        &mut self,
        file: &SourceFile,
        entry: EntryRef,
        code: LoadErrorCode,
        key: &[&str],
        message: String,
    ) {
        if !self.room(&message, &CallPath(Vec::new())) {
            return;
        }
        let mut parts = vec![entry.to_string()];
        parts.extend(key.iter().map(|part| (*part).to_owned()));
        self.findings.push(Finding {
            code,
            key: parts,
            file: file.clone(),
            entry,
            path: CallPath(Vec::new()),
            message,
            bound: None,
        });
    }

    /// The checks of each definition: declared kind names, every agent's `inject` against the
    /// providers, and the `who` of uncalled human actions.
    fn definitions(&mut self, found: &[Occurrence<'_>]) {
        for (name, defined) in &self.namespace.kinds {
            if let Some(FrontmatterDecl::Builtin(builtin)) = &defined.value.frontmatter
                && data_only(builtin.as_str()).is_none()
            {
                self.of_definition(
                    &defined.file,
                    EntryRef::new(EntryCategory::Kind, name.as_str()),
                    LoadErrorCode::UnknownKind,
                    &[builtin.as_str()],
                    format!("`builtin: {builtin}` names no built-in data-only kind"),
                );
            }
        }
        for (name, defined) in &self.namespace.agents {
            for provider in &defined.value.inject {
                if builtins::provider(provider.as_str()).is_none() {
                    self.of_definition(
                        &defined.file,
                        EntryRef::new(EntryCategory::Agent, name.as_str()),
                        LoadErrorCode::UnknownProvider,
                        &["inject", provider.as_str()],
                        format!("`{provider}` is no provider"),
                    );
                }
            }
        }
        let called: BTreeSet<&Name> = found
            .iter()
            .filter(|o| o.called.action().is_some())
            .map(|o| &o.site.call)
            .collect();
        for (name, defined) in &self.namespace.actions {
            let action = &defined.value;
            let entry = EntryRef::new(EntryCategory::Action, name.as_str());
            let mut declared: Vec<&Name> = Vec::new();
            for input in action.inputs.values() {
                declared.extend(kind_names(&input.kind));
            }
            declared.extend(action.outputs.values().map(|output| &output.kind));
            for param in action.params.values() {
                if let ParamDecl::Action { outputs } = param {
                    declared.extend(outputs.values());
                }
            }
            let unknown: BTreeSet<&Name> = declared
                .into_iter()
                .filter(|kind| self.kinds.resolve(kind.as_str()).is_none())
                .collect();
            for kind in unknown {
                self.of_definition(
                    &defined.file,
                    entry.clone(),
                    LoadErrorCode::UnknownKind,
                    &[kind.as_str()],
                    format!(
                        "`{kind}` names no kind: no custom kind, built-in data-only kind or \
                         provided kind"
                    ),
                );
            }
            if let ActionImpl::Human { who, .. } = &action.impl_
                && !called.contains(name)
                && let ParamValue::Value(value) = &who.action
                && !self.context.tracker_actions.contains(value)
            {
                self.of_definition(
                    &defined.file,
                    entry,
                    LoadErrorCode::UnknownTrackerAction,
                    &[value],
                    format!("`who` names `{value}`, which is no tracker action of the project"),
                );
            }
        }
    }

    /// The checks of one occurrence.
    fn occurrence(&mut self, o: &Occurrence<'_>) {
        let call = o.site.call.as_str();
        match o.called {
            Called::Builtin(signature) => {
                self.builtin_params(o, signature);
                match signature.inputs {
                    Inputs::Fixed(inputs) => {
                        self.bindings(o, InputsOf::Builtin(inputs), &format!("`{call}`"));
                    }
                    Inputs::OfParam(param) => {
                        let assessment = literal(o.site, param)
                            .and_then(|name| Name::parse(name).ok())
                            .and_then(|name| self.namespace.actions.get(&name).map(|d| (name, d)));
                        if let Some((name, defined)) = assessment {
                            let label = format!("`{name}`, the `{param}` of `{call}`");
                            self.bindings(o, InputsOf::Namespace(&defined.value.inputs), &label);
                        }
                    }
                }
                let known: BTreeSet<String> = builtins::known_outcomes(signature, &o.site.params)
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
                if let Some(events) = signature
                    .params
                    .iter()
                    .find(|param| param.ty == ParamType::Events)
                {
                    self.events(o, events.name);
                    self.unnamed_events(o, &known);
                } else {
                    self.outcomes(o, &known);
                }
            }
            Called::Instance(action) | Called::Definition(action) => {
                self.bindings(o, InputsOf::Namespace(&action.inputs), &format!("`{call}`"));
                for (param, decl) in &action.params {
                    if let ParamDecl::Action { outputs } = decl
                        && let Some(named) = literal(o.site, param.as_str())
                    {
                        let required: Vec<(String, Source)> = outputs
                            .iter()
                            .map(|(output, kind)| (output.to_string(), Source::named(kind)))
                            .collect();
                        self.action_outputs(o, param.as_str(), named, &required, false);
                    }
                }
                if matches!(o.called, Called::Instance(_)) {
                    self.sequence_outputs(o, action);
                } else {
                    self.cut_settings(o);
                }
                self.outcomes(o, &known_outcomes(action));
                self.who(o, action);
            }
            Called::Unknown => {}
        }
    }

    /// The kind of the output `output` of what `call` names, `None` when it has no such output.
    fn output_kind(&self, call: &Name, output: &Name) -> Option<Source> {
        match self.namespace.actions.get(call) {
            Some(defined) => defined
                .value
                .outputs
                .get(output)
                .map(|decl| Source::named(&decl.kind)),
            None => builtins::signature(call.as_str())?
                .outputs
                .iter()
                .find(|sig| sig.name == output.as_str())
                .map(|sig| Source::builtin(sig.kind)),
        }
    }

    /// The outputs of the action `name`: a namespace action's, or a built-in's unless
    /// `namespace_only`; `None` when it names no such action.
    fn outputs_of(&self, name: &str, namespace_only: bool) -> Option<BTreeMap<String, Source>> {
        let parsed = Name::parse(name).ok()?;
        if let Some(defined) = self.namespace.actions.get(&parsed) {
            return Some(
                defined
                    .value
                    .outputs
                    .iter()
                    .map(|(output, decl)| (output.to_string(), Source::named(&decl.kind)))
                    .collect(),
            );
        }
        if namespace_only {
            return None;
        }
        builtins::signature(name).map(|signature| {
            signature
                .outputs
                .iter()
                .map(|sig| (sig.name.to_owned(), Source::builtin(sig.kind)))
                .collect()
        })
    }

    /// Checks the action `named`, the value of the `type: action` parameter `param`, against the
    /// outputs it must have. A built-in's parameter names a namespace action, or is refused as a
    /// `missing_name`.
    fn action_outputs(
        &mut self,
        o: &Occurrence<'_>,
        param: &str,
        named: &str,
        required: &[(String, Source)],
        builtin: bool,
    ) {
        let call = o.site.call.as_str();
        let Some(outputs) = self.outputs_of(named, builtin) else {
            if builtin {
                self.at(
                    o,
                    LoadErrorCode::MissingName,
                    &[call, param, named],
                    format!("the `{param}` of `{call}` names `{named}`, but no action is named so"),
                    None,
                );
            }
            return;
        };
        for (output, kind) in required {
            let found = outputs.get(output);
            if found == Some(kind) {
                continue;
            }
            let has = match found {
                Some(other) => format!("its `{output}` is `{other}`"),
                None => format!("it has no `{output}`"),
            };
            self.at(
                o,
                LoadErrorCode::ActionOutputs,
                &[call, param, named, output],
                format!(
                    "the `{param}` of `{call}` names `{named}`, which must output `{output}` of \
                     kind `{kind}`, but {has}"
                ),
                None,
            );
        }
    }

    /// Checks a built-in call's load-time parameters: each required one given, none undeclared,
    /// each action-valued one naming a namespace action with the outputs it must have, each mode
    /// or threshold resolved, and no `$setting` at any other parameter. A call of a built-in that
    /// takes a mode or a threshold is kept with both resolved.
    fn builtin_params(&mut self, o: &Occurrence<'_>, signature: &BuiltinSignature) {
        let call = signature.name;
        let mut verdict = signature
            .params
            .iter()
            .any(|sig| matches!(sig.ty, ParamType::Mode | ParamType::Threshold))
            .then(|| VerdictCall::new(o));
        for param in signature.params {
            let given = o.site.params.keys().any(|name| name.as_str() == param.name);
            // A missing event list is `no_events` (`events`).
            if !param.optional && !given && param.ty != ParamType::Events {
                self.at(
                    o,
                    LoadErrorCode::MissingParam,
                    &[call, param.name],
                    format!(
                        "`{call}` declares the parameter `{}`, which this call does not give",
                        param.name
                    ),
                    None,
                );
            }
        }
        self.one_of(o, signature);
        for param in o.site.params.keys() {
            let Some(sig) = signature.params.iter().find(|p| p.name == param.as_str()) else {
                self.at(
                    o,
                    LoadErrorCode::UnknownParam,
                    &[call, param.as_str()],
                    format!("`{call}` declares no parameter `{param}`"),
                    None,
                );
                continue;
            };
            if let ParamType::Action { outputs } = sig.ty
                && let Some(named) = literal(o.site, param.as_str())
            {
                let required: Vec<(String, Source)> = outputs
                    .iter()
                    .map(|(output, kind)| ((*output).to_owned(), Source::builtin(*kind)))
                    .collect();
                self.action_outputs(o, sig.name, named, &required, true);
            }
            let arg = &o.site.params[param];
            if let Some(verdict) = &mut verdict {
                self.setting_arg(o, sig, arg, verdict);
            } else if let ParamArg::Setting(reference) = arg {
                self.setting_misplaced(o, sig.name, reference);
            }
        }
        if let Some(verdict) = verdict {
            self.verdicts.push(verdict);
        }
    }

    /// Refuses a call of a built-in whose signature names [`BuiltinSignature::one_of`]
    /// parameters unless it gives exactly one of them: none is `missing_param`, more than one
    /// `param_form`.
    fn one_of(&mut self, o: &Occurrence<'_>, signature: &BuiltinSignature) {
        if signature.one_of.is_empty() {
            return;
        }
        let call = signature.name;
        let given: Vec<&str> = signature
            .one_of
            .iter()
            .copied()
            .filter(|name| o.site.params.keys().any(|given| given.as_str() == *name))
            .collect();
        let names = signature.one_of.join("`, `");
        match given.as_slice() {
            [_] => {}
            [] => {
                let mut fields = vec![call];
                fields.extend(signature.one_of);
                self.at(
                    o,
                    LoadErrorCode::MissingParam,
                    &fields,
                    format!("`{call}` takes one of `{names}`, and this call gives none"),
                    None,
                );
            }
            several => {
                let mut fields = vec![call];
                fields.extend(several);
                self.at(
                    o,
                    LoadErrorCode::ParamForm,
                    &fields,
                    format!("`{call}` takes only one of `{names}`, and this call gives more"),
                    None,
                );
            }
        }
    }

    /// Refuses the `$setting` `reference` at the parameter `param`, which is neither a mode nor a
    /// threshold, and reaches none.
    fn setting_misplaced(&mut self, o: &Occurrence<'_>, param: &str, reference: &SettingRef) {
        let (call, text) = (o.site.call.as_str(), reference.to_string());
        self.at(
            o,
            LoadErrorCode::ParamForm,
            &[call, param, &text],
            format!(
                "the `{param}` of `{call}` is `{text}`, but only a mode or threshold argument \
                 takes a `$setting`"
            ),
            None,
        );
    }

    /// Resolves the argument `arg` of the built-in parameter `sig` of a call kept as `verdict`,
    /// a mode or a threshold, into `verdict`.
    fn setting_arg(
        &mut self,
        o: &Occurrence<'_>,
        sig: &ParamSig,
        arg: &ParamArg,
        verdict: &mut VerdictCall,
    ) {
        match self.resolve(o, sig.name, sig.ty, arg) {
            Some(Argument::Mode(mode)) => verdict.mode = Some(mode),
            Some(Argument::Threshold(threshold)) => verdict.threshold = Some(threshold),
            None => {}
        }
    }

    /// The argument `arg` of the parameter `param`, typed `ty`, resolved against the settings:
    /// an absent path is `unknown_setting`, a value of the wrong type `param_type`, and a
    /// `$setting` at a type that is neither a mode nor a threshold `param_form`.
    fn resolve(
        &mut self,
        o: &Occurrence<'_>,
        param: &str,
        ty: ParamType,
        arg: &ParamArg,
    ) -> Option<Argument> {
        let call = o.site.call.as_str();
        let Some(resolved) = settings::argument(&self.context.settings, ty, arg) else {
            if let ParamArg::Setting(reference) = arg {
                self.setting_misplaced(o, param, reference);
            }
            return None;
        };
        let written = match arg {
            ParamArg::Text(value) => value.to_string(),
            ParamArg::Setting(reference) => reference.to_string(),
            ParamArg::Other(value) => value.to_string(),
        };
        match resolved {
            Ok(argument) => return Some(argument),
            Err(Problem::Absent(path)) => self.at(
                o,
                LoadErrorCode::UnknownSetting,
                &[call, param, &path],
                format!(
                    "the `{param}` of `{call}` is `{written}`, but the settings hold no `{path}`"
                ),
                None,
            ),
            Err(Problem::WrongType(why)) => self.at(
                o,
                LoadErrorCode::ParamType,
                &[call, param, &written],
                format!("the `{param}` of `{call}` is `{written}`, and {why}"),
                None,
            ),
        }
        None
    }

    /// Checks each value given at a call phase 3 cut, whose instance is never walked, against
    /// every built-in parameter type its parameter reaches: a literal or a `$setting` against a
    /// mode or threshold, and a `$setting` at any other type refused.
    fn cut_settings(&mut self, o: &Occurrence<'_>) {
        for (param, arg) in &o.site.params {
            if matches!(arg, ParamArg::Text(ParamValue::Param(_))) {
                continue;
            }
            let reached = self
                .reach
                .get(&o.site.call)
                .and_then(|params| params.get(param))
                .cloned()
                .unwrap_or_default();
            for ty in reached {
                if matches!(ty, ParamType::Mode | ParamType::Threshold) {
                    self.resolve(o, param.as_str(), ty, arg);
                } else if let ParamArg::Setting(reference) = arg {
                    self.setting_misplaced(o, param.as_str(), reference);
                }
            }
        }
    }

    /// Checks each `with` binding of `o` against `inputs`, and each required input bound.
    /// `label` names the action whose inputs they are.
    fn bindings(&mut self, o: &Occurrence<'_>, inputs: InputsOf<'_>, label: &str) {
        for (input, binding) in &o.site.with {
            let input = input.as_str();
            let Some(wanted) = inputs.wanted(input) else {
                self.at(
                    o,
                    LoadErrorCode::UnknownInput,
                    &[label, input],
                    format!("{label} declares no input `{input}`"),
                    None,
                );
                continue;
            };
            let Some(sources) = self.source(o, label, input, wanted, binding) else {
                continue;
            };
            if !self.kinds.accepts(wanted, &sources) {
                self.at(
                    o,
                    LoadErrorCode::KindMismatch,
                    &[label, input, &wanted.to_string()],
                    format!("the input `{input}` of {label} takes `{wanted}`"),
                    Some(sources_text(&sources)),
                );
            }
        }
        for input in inputs.required() {
            if !o.site.with.keys().any(|bound| bound.as_str() == input) {
                self.at(
                    o,
                    LoadErrorCode::MissingInput,
                    &[label, &input],
                    format!("{label} requires the input `{input}`, which this call does not bind"),
                    None,
                );
            }
        }
    }

    /// The kinds of `binding`'s source, `None` when it has none to check here: a reference or a
    /// provider found wrong, or a cross-run ref, checked against its candidate origins instead.
    fn source(
        &mut self,
        o: &Occurrence<'_>,
        label: &str,
        input: &str,
        wanted: Wanted<'_>,
        binding: &InputBinding,
    ) -> Option<Vec<Source>> {
        match binding {
            InputBinding::Artefact(reference) => {
                let text = reference.to_string();
                let Some(site) = o
                    .frame
                    .calls
                    .iter()
                    .find(|site| *site_name(site) == reference.call)
                else {
                    self.at(
                        o,
                        LoadErrorCode::UnknownReference,
                        &[label, input, &text],
                        format!(
                            "`{text}` names `{}`, which is no call site of the enclosing call list",
                            reference.call
                        ),
                        None,
                    );
                    return None;
                };
                let kind = self.output_kind(&site.call, &reference.output);
                if kind.is_none() {
                    self.at(
                        o,
                        LoadErrorCode::UnknownReference,
                        &[label, input, &text],
                        format!(
                            "`{text}` names the output `{}`, which `{}` does not declare",
                            reference.output, site.call
                        ),
                        None,
                    );
                }
                kind.map(|kind| vec![kind])
            }
            InputBinding::Input(reference) => {
                let decl = o.frame.inputs.and_then(|inputs| inputs.get(&reference.0));
                let Some(decl) = decl else {
                    let text = reference.to_string();
                    self.at(
                        o,
                        LoadErrorCode::UnknownReference,
                        &[label, input, &text],
                        format!("`{text}` names no input of the enclosing action"),
                        None,
                    );
                    return None;
                };
                Some(
                    kind_names(&decl.kind)
                        .into_iter()
                        .map(Source::named)
                        .collect(),
                )
            }
            InputBinding::Provider(provider) => {
                let name = provider.provided.as_str();
                let Some(entry) = builtins::provider(name) else {
                    self.at(
                        o,
                        LoadErrorCode::UnknownProvider,
                        &[label, input, name],
                        format!("`{name}` is no provider"),
                        None,
                    );
                    return None;
                };
                match (entry.kind, &provider.reference) {
                    (ProviderKind::Kind(kind), None) => Some(vec![Source::of(kind)]),
                    (ProviderKind::Kind(_), Some(_)) => {
                        self.at(
                            o,
                            LoadErrorCode::ProviderRef,
                            &[label, input, name],
                            format!("the provider `{name}` takes no `ref`"),
                            None,
                        );
                        None
                    }
                    (ProviderKind::ByRef, None) => {
                        self.at(
                            o,
                            LoadErrorCode::ProviderRef,
                            &[label, input, name],
                            format!(
                                "the provider `{name}` needs `ref: <call path>:<output>` beside it"
                            ),
                            None,
                        );
                        None
                    }
                    (ProviderKind::ByRef, Some(reference)) => {
                        let openingless = (name == "origin_run")
                            .then(|| self.openingless(o.pipeline))
                            .flatten();
                        if let Some(form) = openingless {
                            self.at(
                                o,
                                LoadErrorCode::NoOpeningRun,
                                &[label, input, name],
                                format!(
                                    "`{}` is triggered by {form}, which has no opening run, so \
                                     `{name}` provides nothing there",
                                    o.pipeline
                                ),
                                None,
                            );
                        } else {
                            self.cross_run(o, label, input, wanted, name, reference);
                        }
                        None
                    }
                }
            }
            InputBinding::Template(_) => Some(vec![Source::Template]),
            // Phase 3 substitutes every `$param.<name>` binding.
            InputBinding::Param(_) => None,
        }
    }

    /// The trigger form of `pipeline` when it has no opening run: a `pr` trigger holding a
    /// lifecycle or check event, or a `comment` trigger on a PR; `None` otherwise.
    fn openingless(&self, pipeline: &Name) -> Option<&'static str> {
        let trigger = &self.namespace.pipelines.get(pipeline)?.value.trigger;
        match &trigger.on {
            TriggerOn::Pr(pr) => {
                let classes: BTreeSet<PrEventClass> = pr.events.iter().map(|e| e.class()).collect();
                if classes.contains(&PrEventClass::Check) {
                    Some("a pr trigger on check events")
                } else if classes.contains(&PrEventClass::Lifecycle) {
                    Some("a pr trigger on lifecycle events")
                } else {
                    None
                }
            }
            TriggerOn::Comment(comment) if matches!(comment.subject, CommentSubject::Pr(_)) => {
                Some("a comment trigger on a PR")
            }
            TriggerOn::Comment(_) | TriggerOn::Issue(_) => None,
        }
    }

    /// Checks a cross-run ref of `provider` in each of its candidate origins: the call path is a
    /// row there, and its output has a kind `wanted` accepts.
    fn cross_run(
        &mut self,
        o: &Occurrence<'_>,
        label: &str,
        input: &str,
        wanted: Wanted<'_>,
        provider: &str,
        reference: &CrossRunRef,
    ) {
        let text = reference.to_string();
        let count = self.origins.candidates(provider).len() as u64;
        if !self.spend(o, STEP.saturating_mul(count)) {
            return;
        }
        let candidates = self.origins.candidates(provider).to_vec();
        if candidates.is_empty() {
            self.at(
                o,
                LoadErrorCode::CrossRunRef,
                &[label, input, "", provider, &text],
                format!(
                    "no pipeline is a candidate origin for `{provider}`, so `{text}` names nothing"
                ),
                None,
            );
            return;
        }
        for origin in &candidates {
            let mut path = vec![origin.clone()];
            path.extend(reference.path.0.iter().cloned());
            let row = self.ir.table.rows.get(&CallPath(path));
            let problem = match row {
                None => Some(format!(
                    "the call path `{}` is not in the candidate origin `{origin}`",
                    reference.path
                )),
                Some(row) => match self.output_kind(&row.site.call, &reference.output) {
                    None => Some(format!(
                        "`{}` declares no output `{}` in the candidate origin `{origin}`",
                        row.site.call, reference.output
                    )),
                    Some(kind) if !self.kinds.accepts(wanted, std::slice::from_ref(&kind)) => {
                        Some(format!(
                            "`{text}` is `{kind}` in the candidate origin `{origin}`, but the \
                             input `{input}` of {label} takes `{wanted}`"
                        ))
                    }
                    Some(_) => None,
                },
            };
            if let Some(message) = problem {
                self.at(
                    o,
                    LoadErrorCode::CrossRunRef,
                    &[label, input, origin.as_str(), &text],
                    message,
                    None,
                );
            }
        }
    }

    /// Checks a sequence instance's outputs' `from` against its own call list.
    fn sequence_outputs(&mut self, o: &Occurrence<'_>, action: &Action) {
        let ActionImpl::Sequence { calls } = &action.impl_ else {
            return;
        };
        let call = o.site.call.as_str();
        let file = self.namespace.actions[&o.site.call].file.clone();
        let entry = EntryRef::new(EntryCategory::Action, call);
        for (output, decl) in &action.outputs {
            let Some(reference) = &decl.from else {
                continue;
            };
            let text = reference.to_string();
            let output = output.as_str();
            let site = calls.iter().find(|site| *site_name(site) == reference.call);
            let source = site.and_then(|site| self.output_kind(&site.call, &reference.output));
            let (code, key, message, bound) = match source {
                None => (
                    LoadErrorCode::UnknownReference,
                    vec![call, output, &text],
                    format!(
                        "the output `{output}` of `{call}` is taken from `{text}`, which names no \
                         output of its call list"
                    ),
                    None,
                ),
                Some(source) => {
                    let declared = Kinds::One(decl.kind.clone());
                    if self
                        .kinds
                        .accepts(Wanted::Declared(&declared), std::slice::from_ref(&source))
                    {
                        continue;
                    }
                    (
                        LoadErrorCode::KindMismatch,
                        vec![call, output, decl.kind.as_str()],
                        format!("the output `{output}` of `{call}` is `{}`", decl.kind),
                        Some(source.to_string()),
                    )
                }
            };
            self.findings.push(Finding {
                code,
                key: key.into_iter().map(str::to_owned).collect(),
                file: file.clone(),
                entry: entry.clone(),
                path: o.path.clone(),
                message,
                bound,
            });
        }
    }

    /// Checks the event list `param` of a built-in call: given and not empty (`no_events`), a list
    /// of strings (`param_form`; a `$setting` there is already refused), each a catalogue event
    /// (`unknown_event`) given once (`duplicate_event`), and no single `timeout:` on the site
    /// (`timeout_form`).
    fn events(&mut self, o: &Occurrence<'_>, param: &str) {
        let call = o.site.call.as_str();
        let value = o
            .site
            .params
            .iter()
            .find(|(name, _)| name.as_str() == param)
            .map(|(_, value)| value);
        match value {
            None => self.no_events(o, param),
            Some(ParamArg::Setting(_)) => {}
            Some(ParamArg::Other(serde_json::Value::Array(items)))
                if items.iter().all(serde_json::Value::is_string) =>
            {
                if items.is_empty() {
                    self.no_events(o, param);
                }
                let mut seen = BTreeSet::new();
                for name in items.iter().filter_map(serde_json::Value::as_str) {
                    if Event::parse(name).is_none() {
                        self.at(
                            o,
                            LoadErrorCode::UnknownEvent,
                            &[call, param, name],
                            format!(
                                "the `{param}` of `{call}` names `{name}`, which is no event; \
                                 the events are {}",
                                EVENT_NAMES.join(", ")
                            ),
                            None,
                        );
                    } else if !seen.insert(name) {
                        self.at(
                            o,
                            LoadErrorCode::DuplicateEvent,
                            &[call, param, name],
                            format!("the `{param}` of `{call}` names `{name}` more than once"),
                            None,
                        );
                    }
                }
            }
            Some(value) => {
                let written = match value {
                    ParamArg::Text(text) => text.to_string(),
                    ParamArg::Setting(reference) => reference.to_string(),
                    ParamArg::Other(other) => other.to_string(),
                };
                self.at(
                    o,
                    LoadErrorCode::ParamForm,
                    &[call, param, &written],
                    format!(
                        "the `{param}` of `{call}` is `{written}`, but it takes a list of event \
                         names"
                    ),
                    None,
                );
            }
        }
        if let Some(timeout) = &o.site.timeout {
            let written = timeout.to_string();
            self.at(
                o,
                LoadErrorCode::TimeoutForm,
                &[call, "timeout", &written],
                format!("`{call}` takes step-list `timeouts`, never a single `timeout: {written}`"),
                None,
            );
        }
    }

    /// Refuses the missing or empty event list `param` of `o`'s call.
    fn no_events(&mut self, o: &Occurrence<'_>, param: &str) {
        let call = o.site.call.as_str();
        self.at(
            o,
            LoadErrorCode::NoEvents,
            &[call, param],
            format!("`{call}` names no event in `{param}`, which takes a non-empty list"),
            None,
        );
    }

    /// Checks each outcome key of an event list call site against the events it names, `known`:
    /// any other key but `default` is `unnamed_event`.
    fn unnamed_events(&mut self, o: &Occurrence<'_>, known: &BTreeSet<String>) {
        let call = o.site.call.as_str();
        for key in o.site.outcome.keys() {
            let key = key.as_str();
            if key == "default" || known.contains(key) {
                continue;
            }
            let listed: Vec<&str> = known.iter().map(String::as_str).collect();
            self.at(
                o,
                LoadErrorCode::UnnamedEvent,
                &[call, key],
                format!(
                    "this `{call}` call does not name the event `{key}`; it names {}",
                    if listed.is_empty() {
                        "none".to_owned()
                    } else {
                        listed.join(", ")
                    }
                ),
                None,
            );
        }
    }

    /// Checks each outcome key of `o`'s site against `known`; `default` is always allowed.
    fn outcomes(&mut self, o: &Occurrence<'_>, known: &BTreeSet<String>) {
        let call = o.site.call.as_str();
        for key in o.site.outcome.keys() {
            let key = key.as_str();
            if key == "default" || known.contains(key) {
                continue;
            }
            let listed: Vec<&str> = known.iter().map(String::as_str).collect();
            self.at(
                o,
                LoadErrorCode::UnknownOutcome,
                &[call, key],
                format!(
                    "`{call}` never returns `{key}`; it returns {}",
                    listed.join(", ")
                ),
                None,
            );
        }
    }

    /// Checks a human action's `who`, substituted, against the context's tracker action names.
    fn who(&mut self, o: &Occurrence<'_>, action: &Action) {
        let ActionImpl::Human { who, .. } = &action.impl_ else {
            return;
        };
        let value = match &who.action {
            ParamValue::Value(value) => Some(value.as_str()),
            ParamValue::Param(reference) => literal(o.site, reference.0.as_str()),
        };
        let Some(value) = value else {
            return;
        };
        if self.context.tracker_actions.contains(value) {
            return;
        }
        let call = o.site.call.as_str();
        self.at(
            o,
            LoadErrorCode::UnknownTrackerAction,
            &[call, value],
            format!(
                "the `who` of `{call}` is `{value}`, which is no tracker action of the project"
            ),
            None,
        );
    }
}
