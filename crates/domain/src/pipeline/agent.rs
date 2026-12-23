//! Agents and custom artefact kinds, the entries under a document's `agents` and `artefacts`.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

use super::refs::FileRef;
use super::scalar::Name;
use crate::permissions::{Capability, distinct_capabilities};

/// An agent definition. Every key is optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    /// The model it runs on.
    #[serde(default)]
    pub model: Option<String>,
    /// The reasoning effort.
    #[serde(default)]
    pub effort: Option<String>,
    /// The harness that runs it.
    #[serde(default)]
    pub harness: Option<String>,
    /// Its fragments, in order; empty when absent.
    #[serde(default)]
    pub fragments: Vec<FileRef>,
    /// The capabilities it declares, none twice; none when absent or empty. Phase 9 refuses one
    /// outside the project's ceiling.
    #[serde(
        default,
        deserialize_with = "distinct_capabilities",
        skip_serializing_if = "BTreeSet::is_empty"
    )]
    pub capabilities: BTreeSet<Capability>,
    /// The providers whose inputs the agent's jobs receive, in order, none twice; empty when
    /// absent. Phase 4 refuses a name that is no provider.
    #[serde(
        default,
        deserialize_with = "distinct_providers",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[schemars(extend("uniqueItems" = true))]
    pub inject: Vec<Name>,
}

/// Reads an agent's `inject`, refusing a provider listed twice.
fn distinct_providers<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Name>, D::Error> {
    let names = Vec::<Name>::deserialize(deserializer)?;
    let mut seen = BTreeSet::new();
    for name in &names {
        if !seen.insert(name) {
            return Err(D::Error::custom(format!(
                "the provider `{name}` is listed twice"
            )));
        }
    }
    Ok(names)
}

/// The format of a custom kind's artefacts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum KindFormat {
    /// Markdown, the default.
    #[default]
    Markdown,
    /// HTML.
    Html,
}

impl KindFormat {
    /// Whether it is `markdown`, the default.
    pub fn is_markdown(&self) -> bool {
        *self == KindFormat::Markdown
    }
}

/// A custom kind's `frontmatter`: a mapping with exactly one key, `builtin` or `schema`, which is
/// its discriminant.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FrontmatterDecl {
    /// `{ builtin: <data-only kind> }`: the data message of the built-in data-only kind it names,
    /// such as `plan_data`, checks the frontmatter. Phase 4 refuses any other name as
    /// `unknown_kind`.
    Builtin(Name),
    /// `{ schema: <file reference> }`: a JSON Schema 2020-12 file checks the frontmatter. It is a
    /// file position, resolved like `fragments`, `template` and `instructions`.
    Schema(FileRef),
}

/// A custom artefact kind, an entry under `artefacts`. Every key is optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CustomKind {
    /// `markdown` or `html`; `markdown` when absent.
    #[serde(default, skip_serializing_if = "KindFormat::is_markdown")]
    pub format: KindFormat,
    /// What checks its frontmatter; absent, the frontmatter holds no data keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontmatter: Option<FrontmatterDecl>,
    /// The top-level frontmatter field whose value is the action's outcome.
    #[serde(default)]
    pub outcome: Option<Name>,
    /// The artefact template.
    #[serde(default)]
    pub template: Option<FileRef>,
    /// The instructions an agent writing the kind follows.
    #[serde(default)]
    pub instructions: Option<FileRef>,
}
