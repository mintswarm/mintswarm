//! The `check` key of a call site: the keeper check run the engine posts for the call, by name,
//! title and summary templates, and a map from the call's outcomes to conclusions.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

use super::FormError;
use super::refs::FileRef;
use super::scalar::{NOT_NAMES, Name, name_core};

/// The prefix of every check name.
const PREFIX: &str = "mintswarm/";

/// A check name: `mintswarm/` followed by a [`Name`], such as `mintswarm/review`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CheckName(String);

impl CheckName {
    /// Parses a check name, refusing a string without the `mintswarm/` prefix and a suffix that
    /// [`Name::parse`] refuses.
    pub fn parse(text: &str) -> Result<CheckName, FormError> {
        let Some(suffix) = text.strip_prefix(PREFIX) else {
            return Err(FormError::new(
                "check name",
                text,
                "it must start with `mintswarm/`",
            ));
        };
        Name::parse(suffix).map_err(|error| {
            FormError::new(
                "check name",
                text,
                format!(
                    "the part after `mintswarm/` is not a name: {}",
                    error.reason
                ),
            )
        })?;
        Ok(CheckName(text.to_owned()))
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        format!("^{PREFIX}{}$", name_core())
    }

    /// The check name as written.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CheckName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

string_form!(CheckName, custom_schema);

impl JsonSchema for CheckName {
    fn schema_name() -> Cow<'static, str> {
        "CheckName".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        let not_checks: Vec<String> = NOT_NAMES
            .iter()
            .map(|word| format!("{PREFIX}{word}"))
            .collect();
        json_schema!({
            "type": "string",
            "pattern": CheckName::pattern(),
            "not": { "enum": not_checks },
            "description": "A check name: `mintswarm/` followed by a name.",
        })
    }
}

/// A check run's conclusion, or `in_progress` for a run left open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckConclusion {
    /// `success`.
    Success,
    /// `failure`.
    Failure,
    /// `action_required`.
    ActionRequired,
    /// `neutral`.
    Neutral,
    /// `in_progress`: the run stays open.
    InProgress,
}

/// A call site's `check` key: the keeper check run the engine posts for the call.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckSpec {
    /// The check run's name.
    pub name: CheckName,
    /// The title template.
    pub title: FileRef,
    /// The summary template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<FileRef>,
    /// The conclusion of each outcome, by outcome name or `default`.
    pub conclusions: BTreeMap<Name, CheckConclusion>,
    /// The call site whose backward transfers alone start the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Name>,
    /// The `review_result` output whose findings become the run's annotations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Name>,
}
