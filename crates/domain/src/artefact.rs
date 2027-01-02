//! The artefact kinds: the closed set of documents the pipeline writes for a work item, each
//! approvable or evidence.
//!
//! The proto `ArtefactKind` in `api/proto/mintswarm/runner/v1/artefact.proto` is the one list of
//! kinds. `build.rs` generates [`ArtefactKind`] from it, with its serde names, its
//! approvable/evidence split from each value's `artefact_class` option, and its frontmatter
//! mapping from the `artefact_data`, `artefact_without_frontmatter` and `artefact_data_only`
//! options: [`ArtefactKind::data_message`], [`ArtefactKind::has_frontmatter`] and
//! [`ArtefactKind::is_data_only`]. No variant and no mapping is written here. This set is not the selection axis of the tenets,
//! [`crate::tenets::Kind`].
//!
//! `build.rs` also generates the string and null rule table of the data messages from the same
//! descriptors: one [`MessageRules`] per message reachable from an `artefact_data` option, found
//! by [`message_rules`], with each field's [`StringRule`] from its `string_rule` and `multiline`
//! options and its [`NullRule`] from its `present` option and its message's `never_null` option.
//! The rules are properties of the message: `crates/proto/src/schema.rs` writes the same rules
//! into every serde schema, and the frontmatter reader, `mintswarm_proto::frontmatter`, applies
//! this table to a kind's data keys.

include!(concat!(env!("OUT_DIR"), "/artefact_kind.rs"));

#[cfg(test)]
mod codegen;

#[cfg(test)]
mod rules_codegen;

/// The rule a string field's values follow, from its `string_rule` and `multiline` options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StringRule {
    /// The default: a single line, possibly empty; no carriage return and no line feed.
    SingleLine,
    /// `line`: not empty, and no line feed.
    Line,
    /// `text`: not empty, and may span lines.
    Text,
    /// `multiline`: any string, empty or spanning lines.
    Multiline,
}

/// How a string breaks its [`StringRule`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StringBreach {
    /// It is empty, and the rule is `line` or `text`.
    Empty,
    /// It holds a line break the rule refuses.
    LineBreak,
}

impl StringRule {
    /// How `text` breaks the rule, `None` when it follows it. The rules match the schema's
    /// exactly: a single line refuses a carriage return and a line feed, a `line` refuses an
    /// empty value and a line feed, and a `text` refuses an empty value.
    pub fn breach(self, text: &str) -> Option<StringBreach> {
        match self {
            Self::SingleLine if text.contains(['\r', '\n']) => Some(StringBreach::LineBreak),
            Self::Line | Self::Text if text.is_empty() => Some(StringBreach::Empty),
            Self::Line if text.contains('\n') => Some(StringBreach::LineBreak),
            Self::SingleLine | Self::Line | Self::Text | Self::Multiline => None,
        }
    }
}

/// Whether a field may be absent or `null`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NullRule {
    /// What serde reads: no rule of the table's own.
    Allowed,
    /// A repeated field of a `never_null` message: it may be absent, never `null`.
    NeverNull,
    /// A `present` field: it must be there, and never `null`.
    Present,
}

/// The rules of one field of a data message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldRules {
    /// The field's name, its serde key.
    pub name: &'static str,
    /// The rule of its strings; `None` when it is not a string.
    pub string: Option<StringRule>,
    /// Whether it may be absent or `null`.
    pub null: NullRule,
    /// Whether it is repeated.
    pub list: bool,
    /// The rules of its message, for a message field the table describes.
    pub nested: Option<&'static MessageRules>,
}

/// The rules of one data message's fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MessageRules {
    /// The message's full proto name.
    pub name: &'static str,
    /// Its fields, in their proto order.
    pub fields: &'static [FieldRules],
}

impl MessageRules {
    /// The rules of the field `name`, if the message has it.
    pub fn field(&self, name: &str) -> Option<&'static FieldRules> {
        self.fields.iter().find(|field| field.name == name)
    }
}

include!(concat!(env!("OUT_DIR"), "/string_rules.rs"));

/// The rules of the message `full_name` from `table`, sorted by name.
pub(crate) fn lookup(
    table: &[&'static MessageRules],
    full_name: &str,
) -> Option<&'static MessageRules> {
    table
        .binary_search_by(|rules| rules.name.cmp(full_name))
        .ok()
        .and_then(|index| table.get(index).copied())
}

/// The rules of the data message `full_name`, for every message reachable from an
/// `artefact_data` option; `None` for any other name.
pub fn message_rules(full_name: &str) -> Option<&'static MessageRules> {
    lookup(&STRING_RULES, full_name)
}

#[cfg(test)]
mod tests {
    use super::ArtefactKind;

    /// The frontmatter's `artefact` values, `memory_assessment` among them, `decision`, and the data-only `result`, `questions`,
    /// `assumptions`, `access_request`, `gate_report`, `verdict`, `approval_record`,
    /// `approval_package`, `candidate`, `pr_ref`, `refusal`, `steer`, `review_result`,
    /// `floor_record`, `ticket_refs`, `plan_data`, `analysis_data`, `decomposition_data`,
    /// `glossary_changes`, `design_data` and `address_data`.
    const NAMES: [&str; 35] = [
        "analysis",
        "design",
        "plan",
        "decomposition",
        "assessment",
        "handoff",
        "address",
        "gates",
        "review",
        "landing",
        "decision",
        "merge_triage",
        "external_triage",
        "result",
        "questions",
        "assumptions",
        "access_request",
        "gate_report",
        "verdict",
        "approval_record",
        "approval_package",
        "candidate",
        "pr_ref",
        "refusal",
        "steer",
        "review_result",
        "floor_record",
        "ticket_refs",
        "plan_data",
        "analysis_data",
        "decomposition_data",
        "glossary_changes",
        "design_data",
        "address_data",
        "memory_assessment",
    ];

    #[test]
    fn each_name_is_the_serde_name_of_its_kind() {
        for name in NAMES {
            let quoted = format!("\"{name}\"");
            let kind: ArtefactKind = serde_json::from_str(&quoted).expect("the name deserialises");
            assert_eq!(
                serde_json::to_string(&kind).expect("the kind serialises"),
                quoted
            );
            assert_eq!(kind.as_str(), name);
        }
    }

    #[test]
    fn the_names_are_every_kind() {
        let mut all: Vec<&str> = ArtefactKind::ALL.iter().map(|kind| kind.as_str()).collect();
        let mut names = NAMES.to_vec();
        all.sort_unstable();
        names.sort_unstable();
        assert_eq!(all, names);
    }

    #[test]
    fn evidence_is_not_approvable() {
        for kind in ArtefactKind::ALL {
            assert_ne!(kind.is_approvable(), kind.is_evidence(), "{kind:?}");
        }
    }

    #[test]
    fn a_memory_assessment_is_evidence_with_its_data() {
        let kind = ArtefactKind::MemoryAssessment;
        assert!(kind.is_evidence());
        assert!(kind.has_frontmatter());
        assert_eq!(
            kind.data_message(),
            Some("mintswarm.runner.v1.MemoryAssessmentData")
        );
    }

    #[test]
    fn only_decision_has_no_frontmatter() {
        for kind in ArtefactKind::ALL {
            assert_eq!(
                kind.has_frontmatter(),
                kind != ArtefactKind::Decision,
                "{kind:?}"
            );
        }
        assert_eq!(ArtefactKind::Decision.data_message(), None);
    }

    #[test]
    fn every_data_message_has_rules() {
        for kind in ArtefactKind::ALL {
            if let Some(name) = kind.data_message() {
                let rules = super::message_rules(name).expect("the data message has rules");
                assert_eq!(rules.name, name);
            }
        }
        assert_eq!(super::message_rules("mintswarm.runner.v1.NoSuchData"), None);
    }

    #[test]
    fn each_string_rule_refuses_what_it_says() {
        use super::StringBreach::{Empty, LineBreak};
        use super::StringRule;
        let samples = ["", "one line", "two\nlines", "carriage\rreturn"];
        let expected = [
            (
                StringRule::SingleLine,
                [None, None, Some(LineBreak), Some(LineBreak)],
            ),
            (StringRule::Line, [Some(Empty), None, Some(LineBreak), None]),
            (StringRule::Text, [Some(Empty), None, None, None]),
            (StringRule::Multiline, [None, None, None, None]),
        ];
        for (rule, answers) in expected {
            for (sample, answer) in samples.iter().zip(answers) {
                assert_eq!(rule.breach(sample), answer, "{rule:?} {sample:?}");
            }
        }
    }
}
