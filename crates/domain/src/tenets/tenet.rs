//! A tenet's front matter (`<pack>/tenets/<slug>.md`), and the parts packs share with it.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

use super::names::{Domain, Ident, Slug, TenetId};
use super::pack::Scalar;
use super::system::System;

/// What breaking a tenet costs.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Strength {
    /// A blocker finding in review and a hard trigger at landing.
    Must,
    /// A major finding; the change says why it departs.
    Should,
    /// A preference: a minor finding at most.
    May,
}

/// An artefact kind, the axis that decides which stages a tenet reaches.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A design document.
    Design,
    /// An implementation plan.
    Plan,
    /// A decomposition into child issues.
    Decomposition,
    /// A code change.
    Code,
    /// Tests.
    Test,
    /// Documentation.
    Docs,
    /// A pull request's title and description.
    Pr,
}

/// Where a tenet applies. An axis left out means any. In a tenet, a field given replaces the
/// pack's field of the same name and must be narrower; a field left out keeps the pack's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Applies {
    /// The artefact kinds it governs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub kind: Option<Vec<Kind>>,
    /// Named target-system dimensions (lang, tier, runtime, framework, engine…), each a list of
    /// values; `lang` takes canonical language names. A tenet matches when every dimension it
    /// names matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<System>,
    /// The domains it is written for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<Vec<Domain>>,
    /// Globs over the paths it governs: a change's files, or a plan's footprint entries. Not
    /// consulted for artefacts without paths, such as a design. A filter, not an axis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub paths: Option<Vec<String>>,
}

/// How a tenet is checked: a gate of its pack, and the SARIF rule ids in its output that are
/// about this tenet. Without rules, the whole gate result is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Check {
    /// The id of a gate in the pack's `pack.yaml`.
    pub gate: Slug,
    /// SARIF `ruleId`s in the gate's output that map to this tenet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub rules: Option<Vec<String>>,
}

/// A condition on one of the pack's parameters: the tenet applies only when the parameter's
/// value, as resolved for the repository, meets it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    untagged,
    expecting = "a value, a list of values, or { min, max } bounds on an integer"
)]
pub enum Condition {
    /// The value equals this one, such as `true` or `false` for a boolean parameter.
    Is(Scalar),
    /// The value equals one of these.
    OneOf(#[schemars(length(min = 1))] Vec<Scalar>),
    /// An integer value lies within these bounds, both inclusive.
    Range(Bounds),
}

/// Inclusive bounds on an integer parameter; at least one is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Bounds {
    /// The smallest value that meets the condition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<i64>,
    /// The largest value that meets the condition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<i64>,
}

impl Condition {
    /// Whether `value` meets the condition. A value of another type never does.
    pub fn holds(&self, value: &Scalar) -> bool {
        match self {
            Condition::Is(expected) => expected == value,
            Condition::OneOf(values) => values.contains(value),
            Condition::Range(Bounds { min, max }) => match value {
                Scalar::Integer(n) => min.is_none_or(|m| *n >= m) && max.is_none_or(|m| *n <= m),
                _ => false,
            },
        }
    }
}

/// One line of text, never empty: a statement or a context line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Line(String);

impl Line {
    /// The text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Line {
    type Error = LineError;

    fn try_from(value: String) -> Result<Self, LineError> {
        if value.is_empty() || value.contains('\n') {
            Err(LineError(value))
        } else {
            Ok(Line(value))
        }
    }
}

impl From<Line> for String {
    fn from(line: Line) -> String {
        line.0
    }
}

impl JsonSchema for Line {
    fn schema_name() -> Cow<'static, str> {
        "Line".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({ "type": "string", "pattern": "^[^\\n]+$" })
    }
}

/// Text that should have been one non-empty line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineError(pub String);

impl fmt::Display for LineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} must be one non-empty line", self.0)
    }
}

impl std::error::Error for LineError {}

/// The YAML front matter of `<pack>/tenets/<slug>.md`. The Markdown after it holds the
/// Rationale, Implications, Exceptions, Compliant and Contradicting sections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Tenet front matter")]
pub struct FrontMatter {
    /// The canonical id, `<namespace>:<pack>/<slug>`: the namespace from the manifest, the
    /// pack's name and the file's name.
    pub id: TenetId,
    /// One line, imperative; what a stage is told. May use `{{ parameter }}` for variants.
    pub statement: Line,
    /// What breaking it costs.
    pub strength: Strength,
    /// Where it applies, narrowing its pack's defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applies: Option<Applies>,
    /// A more general tenet this one makes concrete, often with a check the general one can't
    /// carry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refines: Option<TenetId>,
    /// How it is checked, if a gate can decide it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<Check>,
    /// Conditions on the pack's parameters, by name; the tenet applies only when every one
    /// holds for the repository's values. Unlike `applies`, these follow the repository's own
    /// choices (an error model, a library in use, a language version), not the work's place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<BTreeMap<Ident, Condition>>,
}
