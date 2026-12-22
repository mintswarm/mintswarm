//! Phase 4's outcome-field, evidence and approves rules, checked once per definition whether or
//! not anything calls it:
//!
//! - **`outcome_enum`:** a kind with an `outcome` field has a schema frontmatter whose root holds
//!   `properties.<field>.enum`, a non-empty list of strings;
//! - **`undeclared_outcome`:** every value of that enum is a known outcome of each agent,
//!   command or human action that has an output of the kind; a sequence's outcomes are its own,
//!   so it is not checked;
//! - **`outcome_outputs`:** an action has at most one required output whose kind has an outcome
//!   field, an output with `required_when` counting as required;
//! - **`provided_output`:** no action output is of a provided kind, which the plane supplies and
//!   no action writes;
//! - **`evidence_subject`:** an `evidence` subject is one of the action's inputs or a provider;
//! - **`evidence_kind`:** the subject has at least one kind the rule binds: an input of which one
//!   declared kind is an artefact kind (a custom or built-in data-only kind, `review_result`
//!   included) or `pr_diff`, or the provider `pr_diff` or a provider of a built-in artefact kind;
//! - **`evidence_outcome`:** every `pass` outcome is a known outcome of the action;
//! - **`approves_outcome`:** every entry of a human action's `approves` is a known outcome of the
//!   action;
//! - **`approves_all`:** at least one known outcome of a human action is not in its `approves`,
//!   so that a held approval has a way on.
//!
//! An `outcome_enum` about a schema names the schema file, the kind and, as a related place, the
//! defining document; one about a kind with no schema names the defining document. Every action
//! rule names the action's file and the action.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::driver::Ir;
use super::kinds::{KindResolver, ResolvedKind};
use super::limits::Findings;
use super::typecheck::known_outcomes;
use super::{EntryCategory, EntryRef, LoadError, LoadErrorCode, SourceFile};
use crate::pipeline::action::{Action, ActionImpl, EvidenceDecl, EvidenceSubject, Kinds};
use crate::pipeline::agent::FrontmatterDecl;
use crate::pipeline::builtins::{self, KindRef, ProviderKind};
use crate::pipeline::refs::CallPath;
use crate::pipeline::scalar::{Name, Outcome};

/// The provided kind the evidence rule binds by name.
const PR_DIFF: &str = "pr_diff";

/// The enum values a kind's outcome field may take, with the schema file that holds them.
struct OutcomeEnum<'a> {
    values: Vec<String>,
    file: &'a SourceFile,
}

/// The strings of `properties.<field>.enum` at the root of `schema`, when it is a non-empty list
/// of strings.
fn enum_of(schema: &Value, field: &Name) -> Option<Vec<String>> {
    let values = schema
        .get("properties")?
        .get(field.as_str())?
        .get("enum")?
        .as_array()?;
    let strings: Option<Vec<String>> = values
        .iter()
        .map(|value| value.as_str().map(str::to_owned))
        .collect();
    strings.filter(|strings| !strings.is_empty())
}

/// The errors the rules find, kept while the phase's findings have room.
struct Sink<'c> {
    errors: Vec<LoadError>,
    cap: &'c mut Findings,
}

impl Sink<'_> {
    /// Keeps `error` while the findings have room.
    fn push(&mut self, error: LoadError) {
        self.cap.push(&mut self.errors, error);
    }

    /// Whether the findings have no room left.
    fn is_full(&self) -> bool {
        self.cap.is_full()
    }
}

/// Every error the outcome-field, evidence and `approves` rules find in `ir`'s namespace, while
/// `cap` has room for them: the outcome values of a kind are checked against every action that
/// outputs it, so the errors grow as the two by each other.
pub(super) fn check(ir: &Ir, kinds: &KindResolver, cap: &mut Findings) -> Vec<LoadError> {
    let mut errors = Sink {
        errors: Vec::new(),
        cap,
    };
    let enums = outcome_enums(ir, &mut errors);
    for (name, defined) in &ir.namespace.actions {
        if errors.is_full() {
            break;
        }
        let action = &defined.value;
        let rules = ActionRules {
            ir,
            kinds,
            file: &defined.file,
            entry: EntryRef::new(EntryCategory::Action, name.as_str()),
            action,
            known: known_outcomes(action),
        };
        rules.provided_outputs(&mut errors);
        rules.undeclared_outcomes(&enums, &mut errors);
        rules.outcome_outputs(&mut errors);
        if let Some(evidence) = &action.evidence {
            rules.evidence(evidence, &mut errors);
        }
        if let ActionImpl::Human { approves, .. } = &action.impl_ {
            rules.approves(approves, &mut errors);
        }
    }
    errors.errors
}

/// The outcome enum of every kind with an outcome field that has one, by kind name; reports
/// `outcome_enum` for every other kind with an outcome field.
fn outcome_enums<'a>(ir: &'a Ir, errors: &mut Sink<'_>) -> BTreeMap<&'a Name, OutcomeEnum<'a>> {
    let mut enums = BTreeMap::new();
    for (name, defined) in &ir.namespace.kinds {
        let Some(field) = &defined.value.outcome else {
            continue;
        };
        let entry = EntryRef::new(EntryCategory::Kind, name.as_str());
        match (&defined.value.frontmatter, ir.schemas.get(name)) {
            (Some(FrontmatterDecl::Schema(_)), Some(schema)) => {
                match enum_of(&schema.schema, field) {
                    Some(values) => {
                        enums.insert(
                            name,
                            OutcomeEnum {
                                values,
                                file: &schema.file,
                            },
                        );
                    }
                    None => errors.push(
                        LoadError::new(
                            LoadErrorCode::OutcomeEnum,
                            schema.file.clone(),
                            format!(
                                "the outcome field `{field}` has no `properties.{field}.enum` of \
                                 strings at the root of the schema"
                            ),
                        )
                        .with_entry(entry)
                        .with_related(vec![(defined.file.clone(), CallPath(Vec::new()))]),
                    ),
                }
            }
            // A schema that did not compile was refused in phase 2.
            (Some(FrontmatterDecl::Schema(_)), None) => {}
            _ => errors.push(
                LoadError::new(
                    LoadErrorCode::OutcomeEnum,
                    defined.file.clone(),
                    format!(
                        "the outcome field `{field}` needs a schema frontmatter, whose \
                         `properties.{field}.enum` lists the outcomes"
                    ),
                )
                .with_entry(entry),
            ),
        }
    }
    enums
}

/// The rules of one action.
struct ActionRules<'a> {
    ir: &'a Ir,
    kinds: &'a KindResolver,
    file: &'a SourceFile,
    entry: EntryRef,
    action: &'a Action,
    known: BTreeSet<String>,
}

impl ActionRules<'_> {
    fn error(&self, code: LoadErrorCode, message: String) -> LoadError {
        LoadError::new(code, self.file.clone(), message).with_entry(self.entry.clone())
    }

    /// Refuses every output of a provided kind.
    fn provided_outputs(&self, errors: &mut Sink<'_>) {
        for (output, decl) in &self.action.outputs {
            if self.kinds.resolve(decl.kind.as_str()) == Some(ResolvedKind::Provided) {
                errors.push(self.error(
                    LoadErrorCode::ProvidedOutput,
                    format!(
                        "the output `{output}` is of the provided kind `{}`, which the plane \
                         supplies and no action writes",
                        decl.kind
                    ),
                ));
            }
        }
    }

    /// Refuses, for any action but a sequence, every enum value of an output kind's outcome
    /// field that is not one of its outcomes.
    fn undeclared_outcomes(&self, enums: &BTreeMap<&Name, OutcomeEnum<'_>>, errors: &mut Sink<'_>) {
        if matches!(self.action.impl_, ActionImpl::Sequence { .. }) {
            return;
        }
        let output_kinds: BTreeSet<&Name> = self
            .action
            .outputs
            .values()
            .map(|decl| &decl.kind)
            .collect();
        for kind in output_kinds {
            let Some(outcome_enum) = enums.get(kind) else {
                continue;
            };
            for value in &outcome_enum.values {
                if errors.is_full() {
                    return;
                }
                if !self.known.contains(value) {
                    errors.push(
                        self.error(
                            LoadErrorCode::UndeclaredOutcome,
                            format!(
                                "the kind `{kind}` it outputs can carry the outcome `{value}`, \
                                 which it does not declare"
                            ),
                        )
                        .with_related(vec![(outcome_enum.file.clone(), CallPath(Vec::new()))]),
                    );
                }
            }
        }
    }

    /// Refuses more than one required output whose kind has an outcome field.
    fn outcome_outputs(&self, errors: &mut Sink<'_>) {
        let carrying: Vec<&Name> = self
            .action
            .outputs
            .iter()
            .filter(|(_, decl)| {
                !decl.optional
                    && self
                        .ir
                        .namespace
                        .kinds
                        .get(&decl.kind)
                        .is_some_and(|kind| kind.value.outcome.is_some())
            })
            .map(|(output, _)| output)
            .collect();
        if carrying.len() > 1 {
            let names: Vec<String> = carrying.iter().map(|o| format!("`{o}`")).collect();
            errors.push(self.error(
                LoadErrorCode::OutcomeOutputs,
                format!(
                    "the required outputs {} each carry an outcome field, and at most one may",
                    names.join(", ")
                ),
            ));
        }
    }

    /// Whether one of `names` is a kind the evidence rule binds; a name that resolves nowhere
    /// counts, since its declaration is refused as `unknown_kind`.
    fn binds(&self, names: &[&Name]) -> bool {
        names
            .iter()
            .any(|name| match self.kinds.resolve(name.as_str()) {
                None | Some(ResolvedKind::Custom(_) | ResolvedKind::Builtin(_)) => true,
                Some(ResolvedKind::Provided) => name.as_str() == PR_DIFF,
            })
    }

    /// Checks the evidence declaration's subject and `pass` outcomes.
    fn evidence(&self, evidence: &EvidenceDecl, errors: &mut Sink<'_>) {
        match &evidence.subject {
            EvidenceSubject::Input(input) => match self.action.inputs.get(input) {
                None => errors.push(self.error(
                    LoadErrorCode::EvidenceSubject,
                    format!("the evidence subject `{input}` is not an input of the action"),
                )),
                Some(decl) => {
                    let names: Vec<&Name> = match &decl.kind {
                        Kinds::One(name) => vec![name],
                        Kinds::Any(names) => names.iter().collect(),
                    };
                    if !self.binds(&names) {
                        errors.push(self.error(
                            LoadErrorCode::EvidenceKind,
                            format!(
                                "the evidence subject `{input}` has no kind the evidence rule \
                                 binds: an artefact, `pr_diff` or `review_result`"
                            ),
                        ));
                    }
                }
            },
            EvidenceSubject::Provider(provider) => {
                let name = provider.provided.as_str();
                match builtins::provider(name).map(|entry| entry.kind) {
                    None => errors.push(self.error(
                        LoadErrorCode::EvidenceSubject,
                        format!("the evidence subject `{{ provided: {name} }}` names no provider"),
                    )),
                    Some(
                        ProviderKind::Kind(KindRef::Builtin(_))
                        | ProviderKind::Kind(KindRef::Provided(PR_DIFF)),
                    ) => {}
                    Some(_) => errors.push(self.error(
                        LoadErrorCode::EvidenceKind,
                        format!(
                            "the evidence subject `{{ provided: {name} }}` supplies no kind the \
                             evidence rule binds: an artefact, `pr_diff` or `review_result`"
                        ),
                    )),
                }
            }
        }
        for outcome in &evidence.pass {
            if !self.known.contains(outcome.as_str()) {
                errors.push(self.error(
                    LoadErrorCode::EvidenceOutcome,
                    format!(
                        "the evidence `pass` outcome `{outcome}` is not an outcome of the action"
                    ),
                ));
            }
        }
    }

    /// Refuses every `approves` entry that is not a known outcome, and a list that holds every
    /// known outcome.
    fn approves(&self, approves: &[Outcome], errors: &mut Sink<'_>) {
        for outcome in approves {
            if !self.known.contains(outcome.as_str()) {
                errors.push(self.error(
                    LoadErrorCode::ApprovesOutcome,
                    format!("the `approves` entry `{outcome}` is not an outcome of the action"),
                ));
            }
        }
        let listed: BTreeSet<&str> = approves.iter().map(Outcome::as_str).collect();
        if self
            .known
            .iter()
            .all(|outcome| listed.contains(outcome.as_str()))
        {
            errors.push(self.error(
                LoadErrorCode::ApprovesAll,
                "every outcome of the action is in `approves`, so a held approval has no way on"
                    .to_owned(),
            ));
        }
    }
}
