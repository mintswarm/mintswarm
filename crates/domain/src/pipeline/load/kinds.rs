//! Kind resolution for phase 4: what a kind name names, the kind a binding source has, and
//! whether an input accepts it.
//!
//! A kind name resolves to a custom kind of the namespace, with the built-in data-only kind its
//! `frontmatter: { builtin }` names, to a built-in data-only kind, or to a provided kind, which a
//! provider supplies and no artefact kind registers. The acceptance rules:
//!
//! - a namespace input accepts a source whose kind is one of its declared kinds;
//! - a built-in's `Kind(k)` accepts exactly `k`;
//! - `any` accepts a custom kind, a built-in data-only kind and a template, never a provided
//!   kind;
//! - `any<X>` accepts a kind whose frontmatter message is `X`'s data message, or has a top-level
//!   field, not repeated, of that message: `X` itself, a custom kind whose `builtin` is `X`, and,
//!   for `any<glossary_changes>`, `plan_data` or a custom kind whose `builtin` is `design_data`.
//!
//! A source of several kinds, a `$in.<name>` whose input is a kind list, is accepted only when
//! every one of them is. A name that resolves nowhere is refused as `unknown_kind` where it is
//! declared, so acceptance never refuses it a second time.

use std::collections::BTreeMap;
use std::fmt;

use super::driver::Namespace;
use crate::artefact::{ArtefactKind, message_rules};
use crate::pipeline::action::Kinds;
use crate::pipeline::agent::FrontmatterDecl;
use crate::pipeline::builtins::{self, InputType, KindRef};
use crate::pipeline::reserved;
use crate::pipeline::scalar::Name;

/// What a kind name names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ResolvedKind {
    /// A custom kind, with the built-in data-only kind its `builtin` frontmatter names, when it
    /// names one.
    Custom(Option<ArtefactKind>),
    /// A built-in data-only kind.
    Builtin(ArtefactKind),
    /// A kind a provider supplies and no artefact kind registers, such as `pr_diff`.
    Provided,
}

/// One kind a binding source may have.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Source {
    /// A kind, by name.
    Kind(String),
    /// A `{ template }` binding's composed text.
    Template,
}

impl Source {
    /// The source of the built-in or provided kind `kind`.
    pub(super) fn of(kind: KindRef) -> Source {
        match kind {
            KindRef::Builtin(kind) => Source::Kind(kind.as_str().to_owned()),
            KindRef::Provided(name) => Source::Kind(name.to_owned()),
        }
    }

    /// The source of the built-in kind `kind`.
    pub(super) fn builtin(kind: ArtefactKind) -> Source {
        Source::Kind(kind.as_str().to_owned())
    }

    /// The source of the kind named `name`.
    pub(super) fn named(name: &Name) -> Source {
        Source::Kind(name.as_str().to_owned())
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Source::Kind(name) => f.write_str(name),
            Source::Template => f.write_str("template"),
        }
    }
}

/// The kinds of a source, joined by `|`.
pub(super) fn sources_text(sources: &[Source]) -> String {
    sources
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("|")
}

/// What an input accepts: a namespace input's declared kinds, or a built-in input's types.
#[derive(Debug, Clone, Copy)]
pub(super) enum Wanted<'a> {
    /// A namespace action's declared kind or kind list.
    Declared(&'a Kinds),
    /// A built-in input's types.
    Types(&'static [InputType]),
}

impl Wanted<'_> {
    /// The kind names a declaration lists; empty for built-in types.
    fn declared(&self) -> Vec<&str> {
        match self {
            Wanted::Declared(Kinds::One(name)) => vec![name.as_str()],
            Wanted::Declared(Kinds::Any(names)) => names.iter().map(Name::as_str).collect(),
            Wanted::Types(_) => Vec::new(),
        }
    }
}

impl fmt::Display for Wanted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let parts: Vec<String> = match self {
            Wanted::Declared(_) => self.declared().into_iter().map(str::to_owned).collect(),
            Wanted::Types(types) => types
                .iter()
                .map(|input| match input {
                    InputType::Kind(kind) => Source::of(*kind).to_string(),
                    InputType::Any => "any".to_owned(),
                    InputType::AnyData(kind) => format!("any<{}>", kind.as_str()),
                })
                .collect(),
        };
        f.write_str(&parts.join("|"))
    }
}

/// The kind names of a namespace, resolved once.
#[derive(Debug, Clone)]
pub(super) struct KindResolver {
    custom: BTreeMap<String, Option<ArtefactKind>>,
}

/// The built-in data-only kind named `name`.
pub(super) fn data_only(name: &str) -> Option<ArtefactKind> {
    reserved::builtin_kinds().find(|kind| kind.as_str() == name)
}

impl KindResolver {
    /// The resolver of `namespace`'s custom kinds.
    pub(super) fn new(namespace: &Namespace) -> KindResolver {
        let custom = namespace
            .kinds
            .iter()
            .map(|(name, defined)| {
                let builtin = match &defined.value.frontmatter {
                    Some(FrontmatterDecl::Builtin(builtin)) => data_only(builtin.as_str()),
                    _ => None,
                };
                (name.as_str().to_owned(), builtin)
            })
            .collect();
        KindResolver { custom }
    }

    /// What `name` names; `None` when it names no kind.
    pub(super) fn resolve(&self, name: &str) -> Option<ResolvedKind> {
        if let Some(builtin) = self.custom.get(name) {
            Some(ResolvedKind::Custom(*builtin))
        } else if let Some(kind) = data_only(name) {
            Some(ResolvedKind::Builtin(kind))
        } else if builtins::provided_kinds().any(|provided| provided == name) {
            Some(ResolvedKind::Provided)
        } else {
            None
        }
    }

    /// Whether `source` resolves: a template always does, a kind when its name names one.
    fn resolves(&self, source: &Source) -> bool {
        match source {
            Source::Kind(name) => self.resolve(name).is_some(),
            Source::Template => true,
        }
    }

    /// The full name of the data message that checks the frontmatter of the kind `name`.
    fn frontmatter_message(&self, name: &str) -> Option<&'static str> {
        match self.resolve(name)? {
            ResolvedKind::Custom(Some(kind)) | ResolvedKind::Builtin(kind) => kind.data_message(),
            ResolvedKind::Custom(None) | ResolvedKind::Provided => None,
        }
    }

    /// Whether one input type accepts one source.
    fn type_accepts(&self, input: InputType, source: &Source) -> bool {
        match (input, source) {
            (InputType::Kind(kind), _) => Source::of(kind) == *source,
            (InputType::Any, Source::Template) => true,
            (InputType::Any, Source::Kind(name)) => matches!(
                self.resolve(name),
                Some(ResolvedKind::Custom(_) | ResolvedKind::Builtin(_))
            ),
            (InputType::AnyData(_), Source::Template) => false,
            (InputType::AnyData(wanted), Source::Kind(name)) => {
                let (Some(wanted), Some(message)) =
                    (wanted.data_message(), self.frontmatter_message(name))
                else {
                    return false;
                };
                message == wanted
                    || message_rules(message).is_some_and(|rules| {
                        rules.fields.iter().any(|field| {
                            !field.list && field.nested.is_some_and(|nested| nested.name == wanted)
                        })
                    })
            }
        }
    }

    /// Whether `wanted` accepts every kind of `sources`. A source or a declared kind that names
    /// no kind is accepted, since its declaration is refused as `unknown_kind`.
    pub(super) fn accepts(&self, wanted: Wanted<'_>, sources: &[Source]) -> bool {
        if !sources.iter().all(|source| self.resolves(source))
            || !wanted
                .declared()
                .iter()
                .all(|name| self.resolve(name).is_some())
        {
            return true;
        }
        sources.iter().all(|source| match wanted {
            Wanted::Declared(_) => match source {
                Source::Kind(name) => wanted.declared().contains(&name.as_str()),
                Source::Template => false,
            },
            Wanted::Types(types) => types.iter().any(|input| self.type_accepts(*input, source)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::agent::CustomKind;
    use crate::pipeline::load::SourceFile;
    use crate::pipeline::load::driver::Defined;

    fn name(text: &str) -> Name {
        Name::parse(text).unwrap()
    }

    /// A resolver of the custom kinds `kinds`, each with the `builtin` it names, if any.
    fn resolver(kinds: &[(&str, Option<&str>)]) -> KindResolver {
        let mut namespace = Namespace::default();
        for (kind, builtin) in kinds {
            let value = CustomKind {
                frontmatter: builtin.map(|builtin| FrontmatterDecl::Builtin(name(builtin))),
                ..CustomKind::default()
            };
            namespace.kinds.insert(
                name(kind),
                Defined {
                    file: SourceFile::project("pipelines/a.yaml"),
                    value,
                },
            );
        }
        KindResolver::new(&namespace)
    }

    fn kind(text: &str) -> Source {
        Source::Kind(text.to_owned())
    }

    const ANY: &[InputType] = &[InputType::Any];
    const PLAN_DATA: &[InputType] = &[InputType::AnyData(ArtefactKind::PlanData)];
    const GLOSSARY: &[InputType] = &[InputType::AnyData(ArtefactKind::GlossaryChanges)];

    #[test]
    fn a_kind_name_resolves_to_a_custom_a_built_in_or_a_provided_kind() {
        let kinds = resolver(&[("plan", Some("plan_data")), ("notes", None)]);
        assert_eq!(
            kinds.resolve("plan"),
            Some(ResolvedKind::Custom(Some(ArtefactKind::PlanData)))
        );
        assert_eq!(kinds.resolve("notes"), Some(ResolvedKind::Custom(None)));
        assert_eq!(
            kinds.resolve("verdict"),
            Some(ResolvedKind::Builtin(ArtefactKind::Verdict))
        );
        assert_eq!(kinds.resolve("decisions"), Some(ResolvedKind::Provided));
        assert_eq!(kinds.resolve("nonesuch"), None);
        assert_eq!(
            resolver(&[("odd", Some("plan"))]).resolve("odd"),
            Some(ResolvedKind::Custom(None)),
            "`plan` names no built-in data-only kind"
        );
    }

    #[test]
    fn a_declared_input_accepts_its_kinds_and_a_union_needs_every_member() {
        let kinds = resolver(&[("plan", None), ("design", None), ("analysis", None)]);
        let one = Kinds::One(name("plan"));
        let two = Kinds::Any(vec![name("plan"), name("design")]);
        assert!(kinds.accepts(Wanted::Declared(&one), &[kind("plan")]));
        assert!(!kinds.accepts(Wanted::Declared(&one), &[kind("design")]));
        assert!(kinds.accepts(Wanted::Declared(&two), &[kind("design")]));
        assert!(kinds.accepts(Wanted::Declared(&two), &[kind("plan"), kind("design")]));
        assert!(!kinds.accepts(Wanted::Declared(&one), &[kind("plan"), kind("design")]));
        assert!(!kinds.accepts(Wanted::Declared(&two), &[kind("analysis")]));
        assert!(!kinds.accepts(Wanted::Declared(&one), &[Source::Template]));
    }

    #[test]
    fn any_accepts_artefact_kinds_and_templates_but_no_provided_kind() {
        let kinds = resolver(&[("plan", None)]);
        let any = Wanted::Types(ANY);
        assert!(kinds.accepts(any, &[kind("plan")]));
        assert!(kinds.accepts(any, &[kind("verdict")]));
        assert!(kinds.accepts(any, &[Source::Template]));
        assert!(!kinds.accepts(any, &[kind("pr_diff")]));
        let with_diff = Wanted::Types(&[
            InputType::Any,
            InputType::Kind(KindRef::Provided("pr_diff")),
        ]);
        assert!(kinds.accepts(with_diff, &[kind("pr_diff")]));
        assert!(!kinds.accepts(with_diff, &[kind("pr_delta")]));
    }

    #[test]
    fn a_template_fits_only_any() {
        let kinds = resolver(&[]);
        assert!(!kinds.accepts(Wanted::Types(PLAN_DATA), &[Source::Template]));
        let exact = Wanted::Types(&[InputType::Kind(KindRef::Builtin(ArtefactKind::Verdict))]);
        assert!(!kinds.accepts(exact, &[Source::Template]));
        assert!(kinds.accepts(exact, &[kind("verdict")]));
    }

    #[test]
    fn any_plan_data_accepts_only_kinds_whose_frontmatter_is_plan_data() {
        let kinds = resolver(&[
            ("plan", Some("plan_data")),
            ("bare", None),
            ("analysis", Some("analysis_data")),
        ]);
        let wanted = Wanted::Types(PLAN_DATA);
        assert!(kinds.accepts(wanted, &[kind("plan")]));
        assert!(kinds.accepts(wanted, &[kind("plan_data")]));
        assert!(!kinds.accepts(wanted, &[kind("bare")]));
        assert!(!kinds.accepts(wanted, &[kind("analysis")]));
        assert!(!kinds.accepts(wanted, &[kind("pr_diff")]));
    }

    #[test]
    fn any_glossary_changes_accepts_a_message_that_holds_the_changes_as_a_field() {
        let kinds = resolver(&[
            ("plan", Some("plan_data")),
            ("design", Some("design_data")),
            ("decomposition", Some("decomposition_data")),
        ]);
        let wanted = Wanted::Types(GLOSSARY);
        for accepted in [
            "glossary_changes",
            "plan_data",
            "design_data",
            "plan",
            "design",
        ] {
            assert!(kinds.accepts(wanted, &[kind(accepted)]), "{accepted}");
        }
        for refused in ["decomposition", "decomposition_data", "verdict"] {
            assert!(!kinds.accepts(wanted, &[kind(refused)]), "{refused}");
        }
    }

    #[test]
    fn a_name_that_resolves_nowhere_is_left_to_unknown_kind() {
        let kinds = resolver(&[("plan", None)]);
        let one = Kinds::One(name("plan"));
        assert!(kinds.accepts(Wanted::Declared(&one), &[kind("nonesuch")]));
        let typo = Kinds::One(name("plna"));
        assert!(kinds.accepts(Wanted::Declared(&typo), &[kind("plan")]));
    }

    #[test]
    fn wanted_and_sources_are_written_as_the_language_spells_them() {
        let two = Kinds::Any(vec![name("plan"), name("pr_diff")]);
        assert_eq!(Wanted::Declared(&two).to_string(), "plan|pr_diff");
        let types = Wanted::Types(&[
            InputType::Any,
            InputType::AnyData(ArtefactKind::PlanData),
            InputType::Kind(KindRef::Provided("pr_diff")),
        ]);
        assert_eq!(types.to_string(), "any|any<plan_data>|pr_diff");
        assert_eq!(
            sources_text(&[kind("plan"), Source::Template]),
            "plan|template"
        );
    }
}
