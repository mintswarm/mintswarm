//! A permission rule's document, the files a policy is built from, and where a rule came from.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Ceiling;
use crate::names::named_enum;
use crate::pipeline::Version;

named_enum! {
    /// Whether a rule allows or denies what it matches.
    #[derive(Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "lowercase")]
    pub enum Effect {
        /// Allow the use.
        Allow => "allow",
        /// Deny the use, before any allow is considered.
        Deny => "deny",
    }
}

/// A permission grant's document. Its path, `permissions/<agent>/<capability>/<name>.yaml`, says
/// which agent and capability it is for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct Rule {
    /// The format version, `1`.
    pub version: Version,
    /// Whether the rule allows or denies; `read`, `search` and `edit` take `deny` only.
    pub effect: Effect,
    /// The matcher, in the capability's language.
    #[serde(rename = "match")]
    pub matcher: String,
    /// `shell` only: whether the matcher takes the whole command instead of a prefix.
    #[serde(default)]
    pub exact: bool,
    /// Why the rule is there, for people.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

read_from_mapping!(Rule);

/// The ceiling with the file it was read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CeilingFile {
    /// The path its `job_config` row records.
    pub path: String,
    /// The lower-case hex sha256 of the file's bytes.
    pub blob: String,
    /// The ceiling.
    pub ceiling: Ceiling,
}

/// A file under `permissions/` at the settings location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantFile {
    /// The lower-case hex sha256 of the file's bytes.
    pub blob: String,
    /// The rule, or why the file does not read as one.
    pub rule: Result<Rule, UnreadableFile>,
}

/// A file that does not read as a rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadableFile {
    /// The effect, when that much can be read. A file without one may be a deny.
    pub effect: Option<Effect>,
    /// Why the file does not read.
    pub reason: String,
}

impl GrantFile {
    /// Reads a grant from its parsed document. A caller whose file does not parse builds the
    /// [`UnreadableFile`] itself, without an effect.
    pub fn from_value(blob: String, document: Value) -> GrantFile {
        let effect = document
            .get("effect")
            .and_then(|effect| Effect::deserialize(effect).ok());
        let rule = serde_json::from_value(document).map_err(|error| UnreadableFile {
            effect,
            reason: error.to_string(),
        });
        GrantFile { blob, rule }
    }
}

/// The file a policy's rule came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    remote = "Self",
    tag = "kind",
    rename_all = "lowercase",
    deny_unknown_fields
)]
pub enum RuleSource {
    /// A deny of the ceiling.
    Ceiling {
        /// The path its `job_config` row records.
        path: String,
        /// The lower-case hex sha256 of the file's bytes.
        blob: String,
    },
    /// A permission grant.
    Grant {
        /// The path relative to the settings location.
        path: String,
        /// The lower-case hex sha256 of the file's bytes.
        blob: String,
    },
}

read_from_mapping!(RuleSource);

impl RuleSource {
    /// The file's path.
    pub fn path(&self) -> &str {
        match self {
            RuleSource::Ceiling { path, .. } | RuleSource::Grant { path, .. } => path,
        }
    }
}
