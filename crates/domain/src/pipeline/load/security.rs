//! Phase 9's credential check. No provider that the provider table flags `credential_bearing` may reach
//! a `command` action, directly, through a `$in.<name>`, through a template placeholder, or
//! through `check_verdict`'s flat `with` into a command or sequence assessment
//! (`credential_under_command`). The table is a parameter of the check
//! ([`credentials_under_command`]), so the rule covers any provider that carries the flag.
//!
//! One resolver gives the flagged providers a binding carries: a `{ provided: <name> }` gives
//! its provider when flagged; a `$in.<name>`, and each `$in.<name>` placeholder of a template,
//! gives what the frame maps that input to; an artefact or `$param.<name>` binding gives
//! nothing. Two walks feed it:
//!
//! - **The occurrence walk.** Every binding of every call occurrence of a `command` action is
//!   resolved in its frame. A frame maps an input to what the binding of that input carries at
//!   the call of the frame's action: the nearest holder whose action declares the frame's
//!   inputs, resolved in that holder's own frame.
//! - **The definition walk.** A built-in whose inputs are those of an action-valued parameter,
//!   given as a literal (`check_verdict`'s assessment), enters that action with the mapping its
//!   flat `with` gives. Entering an action visits the calls of its own chains, and, for a
//!   sequence, every call site of its call list and every call in their chains, each call's
//!   `with` resolved under the mapping to give its callee's mapping; a `command` entered with a
//!   flagged provider on an input is a finding. The definition is read unsubstituted, so a
//!   `$param.<name>` binding, and a nested assessment written as `$param.<name>`, is not
//!   followed. A memo keyed by the action and its whole mapping ends the walk; each entered
//!   `check_verdict` occurrence starts a fresh one.
//!
//! One error is raised per call path and provider: an occurrence-walk finding at the command's
//! call path, a definition-walk finding at the `check_verdict` call path.
//!
//! **Limits.** Assessments can name one another in a chain as long as the namespace's actions,
//! and each `check_verdict` occurrence walks it afresh, so the definition walk keeps the actions
//! it is to enter on a list rather than recursing into them, in the order a depth-first walk
//! enters them. Before it builds the mapping of an action it would enter, it pays the load's
//! budget 1,000 units, or 1,000 per input bound for it when there are more. Past the budget the
//! check gives one `expansion_too_large` at the `check_verdict` call path being followed, in
//! place of its other errors.

use std::collections::{BTreeMap, BTreeSet};

use super::driver::{Check, Ir};
use super::limits::{ASSESSMENT_ENTRY, Budget, Work};
use super::walk::{self, Called, Occurrence};
use super::{LoadContext, LoadError, LoadErrorCode};
use crate::pipeline::action::{Action, ActionImpl};
use crate::pipeline::builtins::{self, Inputs, ProviderEntry};
use crate::pipeline::call::{CallSite, Chain, ChainEntry};
use crate::pipeline::interpolation::{PlaceholderRef, Segment};
use crate::pipeline::refs::{CallPath, InputBinding, ParamArg, ParamValue};
use crate::pipeline::scalar::Name;

/// The flagged providers a binding carries.
type Carried = BTreeSet<&'static str>;

/// An action's inputs, each mapped to the flagged providers its binding carries.
type Mapping = BTreeMap<Name, Carried>;

/// Phase 9's check against `providers`: no provider it flags `credential_bearing` reaches a
/// `command` action.
pub fn credentials_under_command(providers: &'static [ProviderEntry]) -> Check {
    Box::new(move |ir: &mut Ir, _: &LoadContext| {
        let flagged: Carried = providers
            .iter()
            .filter(|entry| entry.credential_bearing)
            .map(|entry| entry.name)
            .collect();
        if flagged.is_empty() {
            return Vec::new();
        }
        let budget = std::mem::take(&mut ir.budget);
        let (budget, errors) = {
            let ir = &*ir;
            let found = walk::occurrences(ir);
            let mut security = Security {
                ir,
                found: &found,
                flagged: &flagged,
                seen: BTreeSet::new(),
                errors: Vec::new(),
                budget,
            };
            let refused = security.occurrences();
            let errors = match refused {
                Some(o) => {
                    let o = &found[o];
                    security
                        .budget
                        .refusal(Work::CheckingCredentials, &o.file, Some(&o.entry), &o.path)
                        .into_iter()
                        .collect()
                }
                None => security.errors,
            };
            (security.budget, errors)
        };
        ir.budget = budget;
        errors
    })
}

/// What one action entered by the definition walk costs: [`ASSESSMENT_ENTRY`], or that for each
/// input bound for it when there are more.
fn entry_price(site: &CallSite) -> u64 {
    ASSESSMENT_ENTRY.saturating_mul(site.with.len().max(1) as u64)
}

/// The flagged providers of `flagged` that `binding` carries, `frame` mapping each input.
fn carried(flagged: &Carried, binding: &InputBinding, frame: &dyn Fn(&Name) -> Carried) -> Carried {
    match binding {
        InputBinding::Provider(provider) => flagged
            .iter()
            .copied()
            .filter(|name| *name == provider.provided.as_str())
            .collect(),
        InputBinding::Input(input) => frame(&input.0),
        InputBinding::Template(template) => template
            .0
            .iter()
            .filter_map(|segment| match segment {
                Segment::Placeholder(PlaceholderRef::Input(input)) => Some(frame(&input.0)),
                _ => None,
            })
            .flatten()
            .collect(),
        InputBinding::Artefact(_) | InputBinding::Param(_) => Carried::new(),
    }
}

/// Whether `action` is a `command` action.
fn command(action: &Action) -> bool {
    matches!(action.impl_, ActionImpl::Command { .. })
}

/// The action-valued parameter a built-in's inputs are taken from, when `site` gives it as a
/// literal.
pub(super) fn assessment(site: &CallSite) -> Option<&str> {
    let signature = builtins::signature(site.call.as_str())?;
    let Inputs::OfParam(param) = signature.inputs else {
        return None;
    };
    site.params
        .iter()
        .find(|(name, _)| name.as_str() == param)
        .and_then(|(_, value)| match value {
            ParamArg::Text(ParamValue::Value(text)) => Some(text.as_str()),
            _ => None,
        })
}

/// Every call of `chain`.
fn calls(chain: &Chain) -> impl Iterator<Item = &CallSite> {
    chain.0.iter().filter_map(|entry| match entry {
        ChainEntry::Call(site) => Some(site),
        _ => None,
    })
}

/// Every chain of a call site: its outcome chains, `on_status` handlers, hooks, `rounds`
/// entries' `exceeded` chains and `timeouts` steps' chains.
fn site_chains(site: &CallSite) -> impl Iterator<Item = &Chain> {
    site.outcome
        .values()
        .chain(site.on_status.values())
        .chain([&site.before, &site.after])
        .chain(site.rounds.iter().map(|rounds| &rounds.exceeded))
        .chain(site.timeouts.iter().map(|step| &step.then))
}

/// Every own chain of an action: its outcome chains, `on_status` handlers, hooks and `rewind`.
fn own_chains(action: &Action) -> impl Iterator<Item = &Chain> {
    action
        .outcome
        .values()
        .chain(action.on_status.values())
        .chain([&action.before, &action.after, &action.rewind])
}

/// The phase 9 walk: the IR, its occurrences, the flagged providers, what it found, and what the
/// load has spent.
struct Security<'r, 'a> {
    ir: &'r Ir,
    found: &'r [Occurrence<'a>],
    flagged: &'r Carried,
    seen: BTreeSet<(CallPath, &'static str)>,
    errors: Vec<LoadError>,
    budget: Budget,
}

/// An action the definition walk is to enter, by its name, with its mapping.
type Pending = (String, Mapping);

impl Security<'_, '_> {
    /// Raises a `credential_under_command` at the occurrence `o` for `provider`, once per call
    /// path and provider.
    fn error(&mut self, o: &Occurrence<'_>, provider: &'static str, message: String) {
        if !self.seen.insert((o.path.clone(), provider)) {
            return;
        }
        self.errors.push(
            LoadError::new(
                LoadErrorCode::CredentialUnderCommand,
                o.file.clone(),
                message,
            )
            .with_entry(o.entry.clone())
            .with_call_path(o.path.clone()),
        );
    }

    /// What the input `name` of the frame of occurrence `o` carries: its binding at the call of
    /// the frame's action, in that call's own frame.
    fn input(&self, o: usize, name: &Name) -> Carried {
        let Some(inputs) = self.found[o].frame.inputs else {
            return Carried::new();
        };
        let mut holder = self.found[o].holder;
        while let Some(h) = holder {
            let declares = self.found[h]
                .called
                .action()
                .is_some_and(|action| std::ptr::eq(&action.inputs, inputs));
            if declares {
                return match self.found[h].site.with.get(name) {
                    Some(binding) => carried(self.flagged, binding, &|x| self.input(h, x)),
                    None => Carried::new(),
                };
            }
            holder = self.found[h].holder;
        }
        Carried::new()
    }

    /// The occurrence walk, and the definition walk from every `check_verdict`-like occurrence;
    /// the occurrence being followed when the budget refused the walk.
    fn occurrences(&mut self) -> Option<usize> {
        let found = self.found;
        for (index, o) in found.iter().enumerate() {
            if let Some(action) = o.called.action()
                && command(action)
            {
                for (input, binding) in &o.site.with {
                    let providers = carried(self.flagged, binding, &|x| self.input(index, x));
                    for provider in providers {
                        let message = format!(
                            "the credential-bearing provider `{provider}` reaches the input \
                             `{input}` of the command action `{}`",
                            o.site.call
                        );
                        self.error(o, provider, message);
                    }
                }
            }
            if !matches!(o.called, Called::Builtin(_)) {
                continue;
            }
            let Some(name) = assessment(o.site) else {
                continue;
            };
            if !self.budget.spend(entry_price(o.site)) {
                return Some(index);
            }
            let mapping: Mapping = o
                .site
                .with
                .iter()
                .map(|(input, binding)| {
                    let providers = carried(self.flagged, binding, &|x| self.input(index, x));
                    (input.clone(), providers)
                })
                .collect();
            let mut memo = BTreeSet::new();
            let mut findings = Vec::new();
            let mut pending: Vec<Pending> = vec![(name.to_owned(), mapping)];
            while let Some((action, mapping)) = pending.pop() {
                let mut entered = Vec::new();
                if !self.enter(
                    &action,
                    mapping,
                    &mut memo,
                    &mut findings,
                    &mut entered,
                    name,
                ) {
                    return Some(index);
                }
                pending.extend(entered.into_iter().rev());
            }
            for (provider, message) in findings {
                self.error(o, provider, message);
            }
        }
        None
    }

    /// Enters the namespace action `name` with `mapping`, once per action and mapping, in the
    /// definition walk from the assessment `verdict`, adding the actions it would enter to
    /// `entered` in order; `false` once the budget refuses one.
    fn enter(
        &mut self,
        name: &str,
        mapping: Mapping,
        memo: &mut BTreeSet<(String, Mapping)>,
        findings: &mut Vec<(&'static str, String)>,
        entered: &mut Vec<Pending>,
        verdict: &str,
    ) -> bool {
        let ir = self.ir;
        let Some(defined) = Name::parse(name)
            .ok()
            .and_then(|name| ir.namespace.actions.get(&name))
        else {
            return true;
        };
        if memo.contains(&(name.to_owned(), mapping.clone())) {
            return true;
        }
        memo.insert((name.to_owned(), mapping.clone()));
        let action = &defined.value;
        if command(action) {
            for (input, providers) in &mapping {
                for provider in providers {
                    findings.push((
                        provider,
                        format!(
                            "the credential-bearing provider `{provider}` reaches, through the \
                             assessment `{}`, the input `{input}` of the command action `{name}`",
                            verdict
                        ),
                    ));
                }
            }
        }
        for chain in own_chains(action) {
            for site in calls(chain) {
                if !self.visit(site, &mapping, entered) {
                    return false;
                }
            }
        }
        if let ActionImpl::Sequence { calls } = &action.impl_ {
            for site in calls {
                if !self.visit(site, &mapping, entered) {
                    return false;
                }
            }
        }
        true
    }

    /// Visits the call `site` of a definition read under `mapping`: its callee, a namespace
    /// action or an assessment its built-in names, to be entered with the mapping its `with`
    /// gives, paid for before the mapping is built, then every call of its chains, which nest
    /// as written. `false` once the budget refuses an entry.
    fn visit(&mut self, site: &CallSite, mapping: &Mapping, entered: &mut Vec<Pending>) -> bool {
        let callee = if self.ir.namespace.actions.contains_key(&site.call) {
            Some(site.call.as_str())
        } else {
            assessment(site)
        };
        if let Some(callee) = callee {
            if !self.budget.spend(entry_price(site)) {
                return false;
            }
            let frame = |x: &Name| mapping.get(x).cloned().unwrap_or_default();
            let bound: Mapping = site
                .with
                .iter()
                .map(|(input, binding)| (input.clone(), carried(self.flagged, binding, &frame)))
                .collect();
            entered.push((callee.to_owned(), bound));
        }
        for chain in site_chains(site) {
            for call in calls(chain) {
                if !self.visit(call, mapping, entered) {
                    return false;
                }
            }
        }
        true
    }
}
